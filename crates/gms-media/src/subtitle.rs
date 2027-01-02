// SPDX-License-Identifier: AGPL-3.0-or-later

//! Associate an external subtitle with one exact video basename.
//! Naming alone cannot establish that the subtitle bytes can be decoded.

pub mod ass;
pub mod pgs;
pub mod webvtt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Format {
    Srt,
    Ass,
    WebVtt,
    Pgs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sidecar {
    pub format: Format,
    /// Lowercase ISO 639-1 or 639-2 code with an optional region. Preserve
    /// the original code length and spelling, including bibliographic forms.
    pub language: Option<String>,
    pub forced: bool,
    pub default: bool,
    pub hearing_impaired: bool,
}

/// Match a single candidate against the complete, case-sensitive video stem.
/// Extensions and dot-separated language and flag fields ignore ASCII case.
/// Free-form stream titles could name another video or edition, so they
/// are deliberately excluded.
/// Callers must resolve any ambiguity between multiple matching videos.
pub fn sidecar(media: &str, candidate: &str) -> Option<Sidecar> {
    let (stem, video) = basename(media)?;
    if !video.eq_ignore_ascii_case("mp4") && !video.eq_ignore_ascii_case("mkv") {
        return None;
    }
    let (name, extension) = basename(candidate)?;
    let mut fields = name.strip_prefix(stem)?.split('.');
    if !fields.next()?.is_empty() {
        return None;
    }
    let format = if extension.eq_ignore_ascii_case("srt") {
        Format::Srt
    } else if extension.eq_ignore_ascii_case("ass") {
        Format::Ass
    } else if extension.eq_ignore_ascii_case("vtt") {
        Format::WebVtt
    } else if extension.eq_ignore_ascii_case("sup") {
        Format::Pgs
    } else {
        return None;
    };
    let mut track = Sidecar {
        format,
        language: None,
        forced: false,
        default: false,
        hearing_impaired: false,
    };
    let mut hi = false;
    for field in fields {
        // The longest supported field is seven bytes, e.g. "foreign" or "spa-419".
        if field.len() > 7 {
            return None;
        }
        let token = field.to_ascii_lowercase();
        let flag = match token.as_str() {
            "default" => &mut track.default,
            "forced" | "foreign" => &mut track.forced,
            "sdh" | "cc" => &mut track.hearing_impaired,
            "hi" => &mut hi,
            code if track.language.is_none() && language(code) => {
                track.language = Some(token);
                continue;
            }
            _ => return None,
        };
        if *flag {
            return None;
        }
        *flag = true;
    }
    // Only the presence of a second language disambiguates the Hindi code.
    if hi {
        if track.language.is_none() {
            track.language = Some("hi".into());
        } else if track.hearing_impaired {
            return None;
        } else {
            track.hearing_impaired = true;
        }
    }
    Some(track)
}

fn basename(value: &str) -> Option<(&str, &str)> {
    if value.contains(['/', '\\']) || value.chars().any(char::is_control) {
        return None;
    }
    let (stem, extension) = value.rsplit_once('.')?;
    (!matches!(stem.trim(), "" | "." | "..")).then_some((stem, extension))
}

/// Validate a lowercase ISO 639-1 or 639-2 code with an optional region.
pub fn language(code: &str) -> bool {
    let base = match code.split_once('-') {
        Some((base, region)) if REGIONS.split_ascii_whitespace().any(|id| id == region) => base,
        Some(_) => return false,
        None => code,
    };
    LANGUAGES.split_ascii_whitespace().any(|id| id == base)
}

// Identifier data only, checked 2027-01-01. ISO permits free use of its
// language and country codes: https://www.iso.org/iso-639-language-code
// ISO 639 sets 1 and 2, both bibliographic and terminological spellings,
// excluding the reserved range. https://www.loc.gov/standards/iso639-2/ascii_8bits.html
const LANGUAGES: &str = "
    aa ab ae af ak am an ar as av ay az ba be bg bi bm bn bo br bs ca ce ch co cr cs cu
    cv cy da de dv dz ee el en eo es et eu fa ff fi fj fo fr fy ga gd gl gn gu gv ha he
    hi ho hr ht hu hy hz ia id ie ig ii ik io is it iu ja jv ka kg ki kj kk kl km kn ko
    kr ks ku kv kw ky la lb lg li ln lo lt lu lv mg mh mi mk ml mn mr ms mt my na nb nd
    ne ng nl nn no nr nv ny oc oj om or os pa pi pl ps pt qu rm rn ro ru rw sa sc sd se
    sg si sk sl sm sn so sq sr ss st su sv sw ta te tg th ti tk tl tn to tr ts tt tw ty
    ug uk ur uz ve vi vo wa wo xh yi yo za zh zu

    aar abk ace ach ada ady afa afh afr ain aka akk alb ale alg alt amh ang anp apa ara
    arc arg arm arn arp art arw asm ast ath aus ava ave awa aym aze bad bai bak bal bam
    ban baq bas bat bej bel bem ben ber bho bih bik bin bis bla bnt bod bos bra bre btk
    bua bug bul bur byn cad cai car cat cau ceb cel ces cha chb che chg chi chk chm chn
    cho chp chr chu chv chy cmc cnr cop cor cos cpe cpf cpp cre crh crp csb cus cym cze
    dak dan dar day del den deu dgr din div doi dra dsb dua dum dut dyu dzo efi egy eka
    ell elx eng enm epo est eus ewe ewo fan fao fas fat fij fil fin fiu fon fra fre frm
    fro frr frs fry ful fur gaa gay gba gem geo ger gez gil gla gle glg glv gmh goh gon
    gor got grb grc gre grn gsw guj gwi hai hat hau haw heb her hil him hin hit hmn hmo
    hrv hsb hun hup hye iba ibo ice ido iii ijo iku ile ilo ina inc ind ine inh ipk ira
    iro isl ita jav jbo jpn jpr jrb kaa kab kac kal kam kan kar kas kat kau kaw kaz kbd
    kha khi khm kho kik kin kir kmb kok kom kon kor kos kpe krc krl kro kru kua kum kur
    kut lad lah lam lao lat lav lez lim lin lit lol loz ltz lua lub lug lui lun luo lus
    mac mad mag mah mai mak mal man mao map mar mas may mdf mdr men mga mic min mis mkd
    mkh mlg mlt mnc mni mno moh mon mos mri msa mul mun mus mwl mwr mya myn myv nah nai
    nap nau nav nbl nde ndo nds nep new nia nic niu nld nno nob nog non nor nqo nso nub
    nwc nya nym nyn nyo nzi oci oji ori orm osa oss ota oto paa pag pal pam pan pap pau
    peo per phi phn pli pol pon por pra pro pus que raj rap rar roa roh rom ron rum run
    rup rus sad sag sah sai sal sam san sas sat scn sco sel sem sga sgn shn sid sin sio
    sit sla slk slo slv sma sme smi smj smn smo sms sna snd snk sog som son sot spa sqi
    srd srn srp srr ssa ssw suk sun sus sux swa swe syc syr tah tai tam tat tel tem ter
    tet tgk tgl tha tib tig tir tiv tkl tlh tli tmh tog ton tpi tsi tsn tso tuk tum tup
    tur tut tvl twi tyv udm uga uig ukr umb und urd uzb vai ven vie vol vot wak wal war
    was wel wen wln wol xal xho yao yap yid yor ypk zap zbl zen zgh zha zho znd zul zun
    zxx zza";

// ISO 3166-1 alpha-2 countries and registered numeric regions (RFC 5646 §2.2.4).
// https://www.iana.org/assignments/language-subtag-registry/language-subtag-registry
const REGIONS: &str = "
    ad ae af ag ai al am ao aq ar as at au aw ax az ba bb bd be bf bg bh bi bj bl bm bn
    bo bq br bs bt bv bw by bz ca cc cd cf cg ch ci ck cl cm cn co cr cu cv cw cx cy cz
    de dj dk dm do dz ec ee eg eh er es et fi fj fk fm fo fr ga gb gd ge gf gg gh gi gl
    gm gn gp gq gr gs gt gu gw gy hk hm hn hr ht hu id ie il im in io iq ir is it je jm
    jo jp ke kg kh ki km kn kp kr kw ky kz la lb lc li lk lr ls lt lu lv ly ma mc md me
    mf mg mh mk ml mm mn mo mp mq mr ms mt mu mv mw mx my mz na nc ne nf ng ni nl no np
    nr nu nz om pa pe pf pg ph pk pl pm pn pr ps pt pw py qa re ro rs ru rw sa sb sc sd
    se sg sh si sj sk sl sm sn so sr ss st sv sx sy sz tc td tf tg th tj tk tl tm tn to
    tr tt tv tw tz ua ug um us uy uz va vc ve vg vi vn vu wf ws ye yt za zm zw
    001 002 003 005 009 011 013 014 015 017 018 019 021 029 030 034 035 039 053 054 057
    061 142 143 145 150 151 154 155 202 419";

#[cfg(test)]
mod tests {
    use super::*;

    // Jellyfin server naming guide, External Subtitles and Audio Tracks
    // (unversioned, checked 2027-01-01). Use synthetic movie and episode names.
    // https://jellyfin.org/docs/general/server/media/movies/#external-subtitles-and-audio-tracks
    // https://jellyfin.org/docs/general/server/media/shows/#external-subtitles-and-audio-tracks
    #[test]
    fn a_language_between_flags_preserves_both_flags() {
        assert_eq!(
            sidecar("Amber.mkv", "Amber.default.en.forced.ass"),
            Some(Sidecar {
                format: Format::Ass,
                language: Some("en".to_owned()),
                forced: true,
                default: true,
                hearing_impaired: false,
            })
        );
    }

    #[test]
    fn bare_suffixes_and_flags_do_not_invent_a_language() {
        for (candidate, format, default, forced, hearing_impaired) in [
            ("Film.srt", Format::Srt, false, false, false),
            ("Film.DEFAULT.ASS", Format::Ass, true, false, false),
            ("Film.Foreign.VtT", Format::WebVtt, false, true, false),
            ("Film.sdh.forced.SUP", Format::Pgs, false, true, true),
        ] {
            assert_eq!(
                sidecar("Film.Mp4", candidate),
                Some(Sidecar {
                    format,
                    language: None,
                    default,
                    forced,
                    hearing_impaired,
                }),
                "{candidate}"
            );
        }
    }

    #[test]
    fn hi_means_hindi_unless_another_language_is_present() {
        for (candidate, language, impaired) in [
            ("Film.hi.srt", "hi", false),
            ("Film.HI.forced.srt", "hi", false),
            ("Film.HI.en.srt", "en", true),
            ("Film.Eng.hi.srt", "eng", true),
            ("Film.hi.cc.srt", "hi", true),
            ("Film.sdh.hin.srt", "hin", true),
        ] {
            let track = sidecar("Film.mkv", candidate).unwrap();
            assert_eq!(track.language.as_deref(), Some(language), "{candidate}");
            assert_eq!(track.hearing_impaired, impaired, "{candidate}");
        }
    }

    #[test]
    fn exact_unicode_stem_keeps_the_episode_and_version_with_their_own_track() {
        let media = "Das Å.海 S01E02 - 1080p.MKV";
        for (code, language) in [
            ("ja", "ja"),
            ("DEU", "deu"),
            ("ger", "ger"),
            ("FRa", "fra"),
            ("de-DE", "de-de"),
            ("pt-BR", "pt-br"),
            ("zh-TW", "zh-tw"),
            ("es-419", "es-419"),
        ] {
            let candidate = format!("Das Å.海 S01E02 - 1080p.{code}.CC.vtt");
            let track = sidecar(media, &candidate).unwrap();
            assert_eq!(track.language.as_deref(), Some(language));
            assert!(track.hearing_impaired);
        }
        for candidate in [
            "Das Å.海 S01E02 - 2160p.ja.srt",
            "Das Å.海 S01E02.ja.srt",
            "Das Å.海 S01E03 - 1080p.ja.srt",
            "das Å.海 S01E02 - 1080p.ja.srt",
            "Das A\u{30a}.海 S01E02 - 1080p.ja.srt",
        ] {
            assert_eq!(sidecar(media, candidate), None, "{candidate}");
        }
    }

    #[test]
    fn neighboring_titles_and_ambiguous_suffixes_are_rejected() {
        for candidate in [
            "Film 2.srt",
            "Film2.en.srt",
            "Films.srt",
            "Film.2.srt",
            "Film - Extended.srt",
            "Film.1080p.srt",
            "Film.themovie.srt",
            "Film.cut.srt",
            "Film.hd.srt",
            "Film.zz.srt",
            "Film.eng.en.srt",
            "Film.fr.de.srt",
            "Film.sdH.cc.srt",
            "Film.hi.hi.srt",
            "Film.fr.hi.cc.srt",
            "Film.forced.foreign.srt",
            "Film.default.DEFAULT.srt",
            "Film.en-XX.srt",
            "Film.en-US-GB.srt",
            "Film.en-999.srt",
            "Film.en_US.srt",
            "Film.éñ.srt",
            "Film..srt",
            "Film.en..srt",
            "Film.en.srt.bak",
            "Film.en.ssa",
            "Film.en.mks",
            "Film.en",
            "Film",
            "Film.srt/",
            "Film.en\0.srt",
        ] {
            assert_eq!(sidecar("Film.mp4", candidate), None, "{candidate:?}");
        }
        assert_eq!(sidecar("Film 2.mp4", "Film.srt"), None);
        assert_eq!(sidecar("Film - Cut.mkv", "Film - Cut 2.de.srt"), None);
    }

    #[test]
    fn only_complete_basenames_are_candidates() {
        for stem in [
            "",
            " ",
            ".",
            "..",
            "/Film",
            "dir/Film",
            r"dir\Film",
            "Film\n",
            "a\0b",
        ] {
            assert_eq!(
                sidecar(&format!("{stem}.mkv"), &format!("{stem}.srt")),
                None,
                "{stem:?}"
            );
        }
        for media in ["Film", "Film.", "Film.avi", "Film.srt", "Film.mkv.bak"] {
            assert_eq!(sidecar(media, "Film.en.srt"), None, "{media}");
        }
    }
}
