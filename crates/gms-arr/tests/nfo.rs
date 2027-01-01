// SPDX-License-Identifier: AGPL-3.0-or-later

//! #50. Synthetic local NFOs for the Jellyfin 12.4.0 target and Kodi v20+
//! conventions. GMS retains conflicting provider IDs for review.
//! <https://jellyfin.org/docs/general/server/metadata/nfo/>
//! <https://kodi.wiki/view/NFO_files/Movies>
//! <https://kodi.wiki/view/NFO_files/TV_shows>
//! <https://kodi.wiki/view/NFO_files/Episodes>

use gms_arr::{
    SnapshotError,
    hints::Value,
    nfo::{Document, Id, Kind, parse},
};

#[test]
fn movie_preserves_conflicting_explicit_ids_and_ignores_actor_metadata() {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <movie>
            <title>  Amber &amp; <![CDATA[Ice]]>  </title>
            <year>2025</year>
            <uniqueid type="tmdb" default="true">71</uniqueid>
            <actor><name>River</name><tmdbid>88</tmdbid></actor>
            <tmdbid>72</tmdbid>
            <uniqueid type="imdb">tt0000042</uniqueid>
            <tvdbid>73</tvdbid>
        </movie>"#;
    assert_eq!(
        parse(xml.as_bytes()),
        Ok(Document {
            kind: Kind::Movie,
            title: Some("Amber & Ice".into()),
            year: Some(2025),
            ids: vec![
                Id::Tmdb(71),
                Id::Tmdb(72),
                Id::Imdb("tt0000042".into()),
                Id::Tvdb(73)
            ],
        })
    );
}

#[test]
fn series_combines_jellyfin_and_kodi_fields_without_guessing_an_untyped_id() {
    let xml = r#"<tvshow>
        <id>14</id><uniqueid>99</uniqueid><uniqueid type="other">98</uniqueid>
        <name>Éclat &#38; &#x96EA;</name><premiered>2024-02-29</premiered>
        <uniqueid type="tvdb">81</uniqueid><imdbid>tt0000073</imdbid>
        <uniqueid type="TMDB">82</uniqueid>
        <set><title>Collection</title><year>2014</year><uniqueid type="tmdb">12</uniqueid></set>
    </tvshow>"#;
    let doc = parse(xml.as_bytes()).unwrap();
    assert_eq!(doc.kind, Kind::TvShow);
    assert_eq!(
        doc.values().collect::<Vec<_>>(),
        [
            Value::Tvdb(81),
            Value::Imdb("tt0000073"),
            Value::Tmdb(82),
            Value::TitleYear {
                title: "Éclat & 雪",
                year: 2024
            },
        ]
    );
}

#[test]
fn episode_uses_its_air_date_and_never_takes_the_shows_year() {
    let xml = b"<episodedetails><title>Dock</title><year>2009</year>
        <premiered>2009-01-01</premiered><aired>2026-03-01</aired>
        <tvdbid>80</tvdbid><tvdbid>81</tvdbid></episodedetails>";
    let doc = parse(xml).unwrap();
    assert_eq!(doc.kind, Kind::Episode);
    assert_eq!(doc.title.as_deref(), Some("Dock"));
    assert_eq!(doc.year, Some(2026));
    assert_eq!(doc.ids, [Id::Tvdb(80), Id::Tvdb(81)]);
    let inherited =
        parse(b"<episodedetails><title>Dock</title><year>2009</year></episodedetails>").unwrap();
    assert_eq!(inherited.year, None);
    assert!(inherited.values().next().is_none());
}

#[test]
fn partial_metadata_does_not_invent_a_title_year_pair() {
    let doc = parse(b"<movie><localtitle>Ice</localtitle><id>72</id></movie>").unwrap();
    assert_eq!(doc.title.as_deref(), Some("Ice"));
    assert!(doc.values().next().is_none());
    let doc = parse(b"<movie><year>2025</year></movie>").unwrap();
    assert_eq!(doc.year, Some(2025));
    assert!(doc.values().next().is_none());
}

#[test]
fn malformed_or_unsafe_xml_never_returns_partial_hints_or_input_in_errors() {
    let bad: &[&[u8]] = &[
        b"",
        b"<movie><tmdbid>71</tmdbid>",
        b"<movie><title>Ice</movie>",
        b"<tvshow/><movie/>",
        b"<season/>",
        b"prefix<movie/>",
        b"<movie/>trailing",
        b"<!DOCTYPE movie SYSTEM 'urn:blocked'><movie/>",
        b"<!DOCTYPE movie [<!ENTITY x 'private'>]><movie><title>&x;</title></movie>",
        b"<?xml-stylesheet href='urn:blocked'?><movie/>",
        b"<movie><plot>&unknown;</plot></movie>",
        b"<movie><plot note='&unknown;'/></movie>",
        b"<movie><title>A & B</title></movie>",
        b"<movie><title>&#x1;</title></movie>",
        b"<movie>\x00</movie>",
        b"<movie><title>\xff</title></movie>",
        b"<movie><title>abc]]>xyz</title></movie>",
        b"<movie><plot>\x01</plot></movie>",
        b"<movie><plot note='&#x1;'/></movie>",
        b"<movie><title>Ice<actor>A</actor></title></movie>",
        b"<movie><uniqueid type='tmdb' type='imdb'>32</uniqueid></movie>",
        b"<movie><bad attr='oops<bad'/></movie>",
        b"<movie><2bad/></movie>",
        b"<?xml version='1.0' encoding='utf-16'?><movie/>",
        b"<?xml version='1.0' encoding='UTF-8' encoding='latin1'?><movie/>",
        b"<movie><?xml version='1.0'?></movie>",
        b"<movie xmlns='urn:other'><tmdbid>1</tmdbid></movie>",
        b"<movie><uniqueid type='tmdb'default='true'>42</uniqueid></movie>",
        b"<movie><plot>&#xFFFE;</plot></movie>",
        b"<movie><plot><!-- badly--formed --></plot></movie>",
        b"<?xml version='1.0'encoding='UTF-8'?><movie/>",
        b"<movie/>\xc2\xa0",
    ];
    for (index, xml) in bad.iter().enumerate() {
        assert_eq!(parse(xml), Err(SnapshotError::InvalidData), "case {index}");
    }
}

#[test]
fn input_and_output_are_accepted_at_the_limits() {
    let title = "é".repeat(2048);
    let ids = "<tmdbid>57</tmdbid>".repeat(64);
    let mut xml = format!("<movie><title>{title}</title>{ids}</movie>").into_bytes();
    xml.resize(1_048_576, b' ');
    let doc = parse(&xml).unwrap();
    assert_eq!(doc.ids, vec![Id::Tmdb(57); 64]);
    assert_eq!(doc.title, Some(title));
    xml.push(b' ');
    assert!(matches!(parse(&xml), Err(SnapshotError::InvalidData)));
}

#[test]
fn invalid_identifiers_and_dates_do_not_fall_back_to_other_fields() {
    for field in [
        "<tmdbid>0</tmdbid>",
        "<imdbid>123</imdbid>",
        "<uniqueid type='tvdb'>+4</uniqueid>",
        "<tvdbid>2147483648</tvdbid>",
        "<year>1080</year>",
        "<year>02025</year>",
        "<title/>",
        "<premiered>1900-02-29</premiered>",
        "<premiered>2026-04-31</premiered>",
        "<premiered>2026-year</premiered>",
        "<releasedate>2020-03-00</releasedate>",
    ] {
        let xml = format!("<movie><tmdbid>42</tmdbid>{field}</movie>");
        assert_eq!(
            parse(xml.as_bytes()),
            Err(SnapshotError::InvalidData),
            "{field}"
        );
    }
}

#[test]
fn contradictory_title_or_year_requires_review_instead_of_inventing_a_pair() {
    for field in [
        "<name>Ochre</name>",
        "<year>2025</year>",
        "<premiered>2020-01-02</premiered>",
    ] {
        let xml = format!("<movie><title>Ice</title><year>2024</year>{field}</movie>");
        assert_eq!(parse(xml.as_bytes()), Err(SnapshotError::Conflict));
    }
}

#[test]
fn utf8_bom_comments_and_agreeing_fields_are_accepted() {
    let xml = "\u{feff}<?xml version='1.0' encoding='utf-8' standalone='yes'?>
        <movie><!--metadata--><title>Ice</title><name>Ice</name><year>2000</year>
        <premiered>2000-02-29</premiered><uniqueid type='tm&#100;b'>5</uniqueid></movie>";
    let doc = parse(xml.as_bytes()).unwrap();
    assert_eq!(doc.ids, [Id::Tmdb(5)]);
    assert_eq!(doc.year, Some(2000));
}

#[test]
fn work_and_output_limits_reject_even_syntactically_valid_documents() {
    for (case, content) in [
        ("input", format!("<plot>{}</plot>", "x".repeat(1_048_576))),
        (
            "depth",
            format!("{}{}", "<x>".repeat(32), "</x>".repeat(32)),
        ),
        (
            "attributes",
            format!(
                "<plot {}/>",
                (0..33).map(|i| format!("a{i}='x' ")).collect::<String>()
            ),
        ),
        ("events", "<x/>".repeat(20_000)),
        ("field", format!("<title>{}</title>", "x".repeat(4097))),
        ("ids", "<tvdbid>1</tvdbid>".repeat(65)),
    ] {
        let xml = format!("<movie>{content}</movie>");
        assert!(
            matches!(parse(xml.as_bytes()), Err(SnapshotError::InvalidData)),
            "{case}"
        );
    }
}
