// SPDX-License-Identifier: AGPL-3.0-or-later

//! Issue #42, T1–T3 and T5. HTTP expectations follow RFC 9110 §§9.3, 14 and
//! 15.5.17. File contents are synthetic transport fixtures with unique offsets.

use std::io::Write;

use axum::{
    body::to_bytes,
    http::header::{ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE},
};
use tempfile::NamedTempFile;

use super::*;

fn original(bytes: &[u8]) -> NamedTempFile {
    let mut source = NamedTempFile::new().unwrap();
    source.write_all(bytes).unwrap();
    source
}

#[tokio::test]
async fn head_describes_the_same_original_as_get_for_both_containers() {
    for (container, media_type, tag) in [
        ("mp4", "video/mp4", *b"ftyp"),
        ("mkv", "video/x-matroska", [0x1a, 0x45, 0xdf, 0xa3]),
    ] {
        let mut bytes = tag.to_vec();
        bytes.extend((1..512_u32).flat_map(u32::to_be_bytes));
        let source = original(&bytes);

        for method in [Method::HEAD, Method::GET] {
            let response = stream(
                source.reopen().unwrap(),
                2048,
                container,
                &method,
                &HeaderMap::new(),
            )
            .await
            .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[ACCEPT_RANGES], "bytes");
            assert_eq!(response.headers()[CONTENT_TYPE], media_type);
            assert_eq!(response.headers()[CONTENT_LENGTH], "2048");
            assert!(!response.headers().contains_key(CONTENT_RANGE));
            let body = to_bytes(response.into_body(), 2048).await.unwrap();
            if method == Method::HEAD {
                assert!(body.is_empty());
            } else {
                assert_eq!(body, bytes);
            }
        }
    }
}

fn range(value: &'static str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(header::RANGE, value.parse().unwrap());
    headers
}

async fn get(source: &NamedTempFile, headers: &HeaderMap) -> Response {
    stream(
        source.reopen().unwrap(),
        source.as_file().metadata().unwrap().len(),
        "mp4",
        &Method::GET,
        headers,
    )
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_a_partial_read_releases_the_file_and_allows_seeking() {
    use axum::body::HttpBody;
    use std::{fs::TryLockError, future::poll_fn, pin::Pin};

    let bytes: Vec<_> = (0..32_768_u32).flat_map(u32::to_be_bytes).collect();
    let source = original(&bytes);
    let handle = source.reopen().unwrap();
    // A lock on this open file description expires when the response lets go.
    handle.try_lock().unwrap();
    let mut body = stream(handle, 131_072, "mp4", &Method::GET, &HeaderMap::new())
        .await
        .unwrap()
        .into_body();
    let first = poll_fn(|cx| Pin::new(&mut body).poll_frame(cx))
        .await
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap();
    assert!(!first.is_empty() && first.len() < bytes.len());
    assert_eq!(first, bytes[..first.len()]);
    assert!(matches!(
        source.as_file().try_lock(),
        Err(TryLockError::WouldBlock)
    ));
    drop(body);
    // Dropping the response can race with the last asynchronous file read
    // releasing its handle. A leaked descriptor must still fail the test.
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            match source.as_file().try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) => {
                    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                }
                Err(error) => panic!("cannot check the released file: {error}"),
            }
        }
    })
    .await
    .expect("the cancelled response kept the file open");

    let response = get(&source, &range("bytes=512-1023")).await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()[ACCEPT_RANGES], "bytes");
    assert_eq!(response.headers()[CONTENT_TYPE], "video/mp4");
    assert_eq!(response.headers()[CONTENT_LENGTH], "512");
    assert_eq!(response.headers()[CONTENT_RANGE], "bytes 512-1023/131072");
    assert_eq!(
        to_bytes(response.into_body(), 512).await.unwrap(),
        bytes[512..1024]
    );
}

#[tokio::test]
async fn a_request_starting_at_the_original_length_returns_no_bytes() {
    let source = original(&[0x5a; 2048]);
    let response = get(&source, &range("bytes=2048-")).await;
    assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(response.headers()[CONTENT_RANGE], "bytes */2048");
    assert_eq!(response.headers()[CONTENT_LENGTH], "0");
    assert!(to_bytes(response.into_body(), 0).await.unwrap().is_empty());
}

#[tokio::test]
async fn seeking_beyond_eof_after_a_successful_range_does_not_repeat_bytes() {
    let bytes: Vec<_> = (0..512_u32).flat_map(u32::to_be_bytes).collect();
    let source = original(&bytes);
    let response = get(&source, &range("bytes=100-199")).await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()[CONTENT_RANGE], "bytes 100-199/2048");
    assert_eq!(response.headers()[CONTENT_LENGTH], "100");
    assert_eq!(
        to_bytes(response.into_body(), 100).await.unwrap(),
        bytes[100..200]
    );

    let response = get(&source, &range("bytes=3000-4095")).await;
    assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(response.headers()[CONTENT_RANGE], "bytes */2048");
    assert!(to_bytes(response.into_body(), 0).await.unwrap().is_empty());
}

#[tokio::test]
async fn bounds_suffixes_open_ends_and_large_decimals_to_the_original() {
    let source = original(b"0123456789");
    for (request, expected, content_range) in [
        ("bytes=0-0", "0", "bytes 0-0/10"),
        ("BYTES= 7-", "789", "bytes 7-9/10"),
        ("bytes=-4", "6789", "bytes 6-9/10"),
        ("bytes=0003-5", "345", "bytes 3-5/10"),
        ("bytes=8-18446744073709551616", "89", "bytes 8-9/10"),
        ("bytes=-18446744073709551616", "0123456789", "bytes 0-9/10"),
    ] {
        let response = get(&source, &range(request)).await;
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT, "{request}");
        assert_eq!(
            response.headers()[CONTENT_RANGE],
            content_range,
            "{request}"
        );
        assert_eq!(
            response.headers()[CONTENT_LENGTH],
            expected.len().to_string()
        );
        assert_eq!(to_bytes(response.into_body(), 10).await.unwrap(), expected);
    }
}

#[tokio::test]
async fn malformed_or_unsatisfiable_byte_ranges_have_no_body() {
    let source = original(b"abc");
    for request in [
        "bytes=-0",
        "bytes=2-1",
        "bytes=+1-",
        "bytes=--1",
        "bytes=abc",
        "bytes=-",
        "bytes=18446744073709551616-",
    ] {
        let response = get(&source, &range(request)).await;
        assert_eq!(
            response.status(),
            StatusCode::RANGE_NOT_SATISFIABLE,
            "{request}"
        );
        assert_eq!(response.headers()[CONTENT_RANGE], "bytes */3");
        assert!(to_bytes(response.into_body(), 0).await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn head_ignores_range_and_keeps_the_full_length() {
    let source = original(b"abc");
    let response = stream(
        source.reopen().unwrap(),
        3,
        "mkv",
        &Method::HEAD,
        &range("bytes=1-2"),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[CONTENT_LENGTH], "3");
    assert!(!response.headers().contains_key(CONTENT_RANGE));
    assert!(to_bytes(response.into_body(), 0).await.unwrap().is_empty());
}

#[tokio::test]
async fn ignores_unknown_units_multi_range_requests_and_unmatched_if_range() {
    let source = original(b"abc");
    let mut repeated = range("bytes=0-0");
    repeated.append(header::RANGE, "bytes=2-2".parse().unwrap());
    let mut conditional = range("bytes=1-2");
    conditional.insert(header::IF_RANGE, "\"old\"".parse().unwrap());
    for headers in [
        repeated,
        range("bytes=0-0,2-2"),
        range("items=0-1"),
        conditional,
    ] {
        let response = get(&source, &headers).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!response.headers().contains_key(CONTENT_RANGE));
        assert_eq!(to_bytes(response.into_body(), 3).await.unwrap(), "abc");
    }
}

#[tokio::test]
async fn empty_files_never_report_a_partial_body() {
    let source = original(&[]);
    for (headers, status) in [
        (HeaderMap::new(), StatusCode::OK),
        (range("bytes=-1"), StatusCode::OK),
        (range("bytes=0-"), StatusCode::RANGE_NOT_SATISFIABLE),
    ] {
        let response = get(&source, &headers).await;
        assert_eq!(response.status(), status);
        assert_eq!(response.headers()[CONTENT_LENGTH], "0");
        if status == StatusCode::RANGE_NOT_SATISFIABLE {
            assert_eq!(response.headers()[CONTENT_RANGE], "bytes */0");
        } else {
            assert!(!response.headers().contains_key(CONTENT_RANGE));
        }
        assert!(to_bytes(response.into_body(), 0).await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn full_get_rewinds_a_previously_read_handle_and_obeys_the_verified_length() {
    use std::io::Read;
    let source = original(b"abc");
    let mut handle = source.reopen().unwrap();
    handle.read_exact(&mut [0]).unwrap();
    source.as_file().write_all(b"later").unwrap();
    let response = stream(handle, 3, "mkv", &Method::GET, &HeaderMap::new())
        .await
        .unwrap();
    assert_eq!(to_bytes(response.into_body(), 3).await.unwrap(), "abc");
}

#[tokio::test]
async fn unsupported_methods_and_containers_return_only_an_error_status() {
    let source = original(b"abc");
    for (method, container, status) in [
        (Method::POST, "mp4", StatusCode::METHOD_NOT_ALLOWED),
        (Method::GET, "other", StatusCode::NOT_FOUND),
    ] {
        let error = stream(
            source.reopen().unwrap(),
            3,
            container,
            &method,
            &HeaderMap::new(),
        )
        .await
        .unwrap_err();
        assert_eq!(error, status);
    }
}
