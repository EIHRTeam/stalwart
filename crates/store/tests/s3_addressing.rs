/*
 * SPDX-License-Identifier: AGPL-3.0-only OR LicenseRef-SEL
 */

use registry::{
    jmap::{IntoValue, JmapValue, JsonPointerPatch, RegistryJsonPropertyPatch},
    pickle::{Pickle, PickledStream},
    schema::{prelude::Property, structs::S3Store},
    types::EnumImpl,
};
use serde_json::{from_slice, from_str, json, to_value, to_vec};

#[test]
fn legacy_s3_records_use_path_style() {
    let config: S3Store =
        from_str(r#"{"bucket":"archive","keyPrefix":"blobs/","verifyAfterWrite":false}"#).unwrap();
    // Version 0, 11 fields, 4 flags. Only keyPrefix is present in the bitmap.
    let legacy = b"\x00\x6a\x00\x17\x09\x02\x01\x0farchive\x01\x01\x01\x84\xa9\x03\x07\x0dblobs/";
    let mut stream = PickledStream::new(legacy).unwrap();
    assert_eq!(S3Store::unpickle(&mut stream).unwrap(), config);
    assert!(stream.eof());
    assert!(!config.virtual_hosted_style);
    assert!(!config.verify_after_write);
    assert!(S3Store::default().verify_after_write);
}

#[test]
fn addressing_patches_survive_save_and_reopen() {
    let property = Property::parse("virtualHostedStyle").unwrap();
    assert_eq!(Property::from_id(1205), Some(property));
    assert_eq!(property.as_str(), "virtualHostedStyle");
    let pointer = from_str(r#""virtualHostedStyle""#).unwrap();

    for verify_after_write in [true, false] {
        let mut config: S3Store = serde_json::from_value(json!({
            "bucket": "archive",
            "keyPrefix": "blobs/",
            "verifyAfterWrite": verify_after_write
        }))
        .unwrap();
        for enabled in [true, false] {
            config
                .patch_property(JsonPointerPatch::new(&pointer), JmapValue::Bool(enabled))
                .unwrap();
            let value = to_value(config.clone().into_value()).unwrap();
            assert_eq!(value["virtualHostedStyle"], enabled);
            assert_eq!(value["verifyAfterWrite"], verify_after_write);
            assert_eq!(value["bucket"], "archive");
            assert_eq!(value["keyPrefix"], "blobs/");
            assert_eq!(
                from_slice::<S3Store>(&to_vec(&config).unwrap()).unwrap(),
                config
            );

            let mut record = vec![0];
            config.pickle(&mut record);
            let mut stream = PickledStream::new(&record).unwrap();
            let reopened = S3Store::unpickle(&mut stream).unwrap();
            assert_eq!(reopened, config);
            assert!(stream.eof());
            config = reopened;
        }
    }
}

#[cfg(feature = "s3")]
#[tokio::test]
async fn addressing_configuration_controls_wire_requests() {
    use std::{process::Stdio, time::Duration};
    use store::{BlobStore, backend::s3::S3Store as Backend};
    use tokio::{net::TcpListener, process::Command, time::timeout};

    const CHILD_CONFIG: &str = "STALWART_S3_ADDRESSING_WIRE_CONFIG";

    // Isolate proxy environment variables so parallel tests retain their own HTTP settings.
    if let Ok(config) = std::env::var(CHILD_CONFIG) {
        let config: S3Store = from_str(&config).unwrap();
        let BlobStore::S3(backend) = Backend::open(config).await.unwrap() else {
            unreachable!()
        };
        let key = b"single";
        backend
            .put_blob(key, b"same object".to_vec())
            .await
            .unwrap();
        assert_eq!(
            backend.get_blob(key, 0..usize::MAX).await.unwrap(),
            Some(b"same object".to_vec())
        );
        assert_eq!(
            backend.get_blob(key, 5..11).await.unwrap(),
            Some(b"object".to_vec())
        );
        assert!(backend.delete_blob(key).await.unwrap());
        backend.delete_blobs(&[key]).await.unwrap();
        return;
    }

    for (authority, base, encoded_base, bucket, prefix, encoded_prefix) in [
        ("storage.example.test", "", "", "archive", "", ""),
        (
            "storage.example.test:9443",
            "/gateway v1/api",
            "/gateway%20v1/api",
            "archive.logs",
            "nested dir/%+/?#雪/",
            "nested%20dir/%25%2B/%3F%23%E9%9B%AA/",
        ),
    ] {
        for enabled in [None, Some(false), Some(true)] {
            let mut config = json!({
                "region": {
                    "@type": "Custom",
                    "url": format!("http://{authority}{base}"),
                    "region": "test-region"
                },
                "bucket": bucket,
                "accessKeyId": {"@type": "Value", "value": "test-access"},
                "secretKey": {"@type": "Value", "secret": "test-secret"},
                "sessionToken": {"@type": "Value", "secret": "test-token"},
                "keyPrefix": prefix,
                "maxRetries": 0
            });
            if let Some(enabled) = enabled {
                config["virtualHostedStyle"] = json!(enabled);
            }
            let (host, root) = if enabled == Some(true) {
                (format!("{bucket}.{authority}"), format!("{encoded_base}/"))
            } else {
                (authority.to_string(), format!("{encoded_base}/{bucket}/"))
            };
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let proxy = format!("http://{}", listener.local_addr().unwrap());
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "addressing_configuration_controls_wire_requests",
                    "--nocapture",
                ])
                .env(CHILD_CONFIG, config.to_string())
                .env("NO_PROXY", "")
                .env("no_proxy", "")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            for name in ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
                command.env(name, &proxy);
            }
            let child = command.spawn().unwrap();
            let server =
                capture_addressing_requests(listener, &host, &root, encoded_prefix, prefix);
            let (_, output) = timeout(Duration::from_secs(15), async {
                tokio::join!(server, child.wait_with_output())
            })
            .await
            .expect("local S3 request test timed out");
            let output = output.unwrap();
            assert!(
                output.status.success(),
                "virtualHostedStyle={enabled:?}, endpoint={authority}{base}\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}

#[cfg(feature = "s3")]
async fn capture_addressing_requests(
    listener: tokio::net::TcpListener,
    host: &str,
    root: &str,
    encoded_prefix: &str,
    prefix: &str,
) {
    use std::collections::BTreeMap;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    // "single" in Stalwart's base32 alphabet, fixed independently of the backend's key builder.
    let object_path = format!("{root}{encoded_prefix}onuw2z9mmu");
    for method in ["PUT", "HEAD", "GET", "GET", "DELETE", "POST"] {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        let path = if method == "POST" {
            format!("{root}?delete")
        } else {
            object_path.clone()
        };
        assert_eq!(line, format!("{method} http://{host}{path} HTTP/1.1\r\n"));
        let mut headers = BTreeMap::new();
        loop {
            line.clear();
            stream.read_line(&mut line).await.unwrap();
            if line == "\r\n" {
                break;
            }
            assert!(!line.is_empty(), "connection closed before request headers");
            let (name, value) = line.trim_end().split_once(':').unwrap();
            headers.insert(name.to_ascii_lowercase(), value.trim().to_string());
        }
        assert_eq!(headers["host"], host);
        assert_eq!(headers["x-amz-security-token"], "test-token");
        let length = headers
            .get("content-length")
            .map_or(0, |value| value.parse::<usize>().unwrap());
        let mut body = vec![0; length];
        stream.read_exact(&mut body).await.unwrap();
        verify_wire_signature(method, &path, &headers, &body);

        let response = match method {
            "PUT" => {
                assert_eq!(body, b"same object");
                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            }
            "HEAD" => "HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n",
            "GET" if headers.contains_key("range") => {
                assert_eq!(headers["range"], "bytes=5-10");
                "HTTP/1.1 206 Partial Content\r\nContent-Length: 6\r\nConnection: close\r\n\r\nobject"
            }
            "GET" => {
                "HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\nsame object"
            }
            "DELETE" => "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            "POST" => {
                let xml = String::from_utf8(body).unwrap();
                assert_eq!(xml.matches("<Key>").count(), 1);
                assert!(xml.contains(&format!("<Key>{prefix}onuw2z9mmu</Key>")));
                "HTTP/1.1 200 OK\r\nContent-Length: 15\r\nConnection: close\r\n\r\n<DeleteResult/>"
            }
            _ => unreachable!(),
        };
        stream
            .get_mut()
            .write_all(response.as_bytes())
            .await
            .unwrap();
    }
}

#[cfg(feature = "s3")]
fn verify_wire_signature(
    method: &str,
    path: &str,
    headers: &std::collections::BTreeMap<String, String>,
    body: &[u8],
) {
    use aws_lc_rs::{
        digest::{SHA256, digest},
        hmac::{HMAC_SHA256, Key, sign},
    };

    // Reconstruct SigV4 from the transmitted bytes without using the S3 signer's URL logic.
    let hex = |bytes: &[u8]| {
        bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    let payload_hash = hex(digest(&SHA256, body).as_ref());
    assert_eq!(headers["x-amz-content-sha256"], payload_hash);
    let authorization = &headers["authorization"];
    let (credentials, signature) = authorization.split_once(",Signature=").unwrap();
    let (credentials, signed_names) = credentials.split_once(",SignedHeaders=").unwrap();
    let date = &headers["x-amz-date"];
    let day = &date[..8];
    let scope = format!("{day}/test-region/s3/aws4_request");
    assert_eq!(
        credentials,
        format!("AWS4-HMAC-SHA256 Credential=test-access/{scope}")
    );
    let expected_names = if method == "POST" {
        "content-md5;host;x-amz-content-sha256;x-amz-date;x-amz-security-token"
    } else {
        "host;x-amz-content-sha256;x-amz-date;x-amz-security-token"
    };
    assert_eq!(signed_names, expected_names);
    let canonical_headers = signed_names
        .split(';')
        .map(|name| format!("{name}:{}\n", headers[name]))
        .collect::<String>();
    let (uri, query) = path
        .strip_suffix("?delete")
        .map_or((path, ""), |uri| (uri, "delete="));
    let canonical =
        format!("{method}\n{uri}\n{query}\n{canonical_headers}\n{signed_names}\n{payload_hash}");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{date}\n{scope}\n{}",
        hex(digest(&SHA256, canonical.as_bytes()).as_ref())
    );
    let mut key = b"AWS4test-secret".to_vec();
    for value in [day, "test-region", "s3", "aws4_request"] {
        key = sign(&Key::new(HMAC_SHA256, &key), value.as_bytes())
            .as_ref()
            .to_vec();
    }
    assert_eq!(
        signature,
        hex(sign(&Key::new(HMAC_SHA256, &key), string_to_sign.as_bytes()).as_ref())
    );
}

#[cfg(feature = "s3")]
#[tokio::test]
#[ignore = "requires STALWART_S3_TEST_CONFIG pointing to a private config for a dual-style bucket"]
async fn both_styles_access_the_same_blobs() {
    use store::{BlobStore, backend::s3::S3Store as Backend};

    let path = std::env::var_os("STALWART_S3_TEST_CONFIG").unwrap();
    let mut settings: serde_json::Value = from_slice(&std::fs::read(path).unwrap()).unwrap();
    settings
        .as_object_mut()
        .unwrap()
        .remove("virtualHostedStyle");
    let mut config: S3Store = serde_json::from_value(settings).unwrap();
    let prefix = config.key_prefix.get_or_insert_default();
    prefix.push_str(&format!("addressing-test-{:032x}/", rand::random::<u128>()));
    config.verify_after_write = true;
    let BlobStore::S3(default_style) = Backend::open(config.clone()).await.unwrap() else {
        unreachable!()
    };
    config.virtual_hosted_style = false;
    let BlobStore::S3(path_style) = Backend::open(config.clone()).await.unwrap() else {
        unreachable!()
    };
    config.virtual_hosted_style = true;
    let BlobStore::S3(virtual_style) = Backend::open(config).await.unwrap() else {
        unreachable!()
    };

    let keys: [&[u8]; 3] = [b"single", b"batch-one", b"batch-two"];
    let data = b"same object";
    let result: trc::Result<bool> = async {
        default_style.put_blob(keys[0], data.to_vec()).await?;
        let path_read = path_style.get_blob(keys[0], 0..usize::MAX).await?;
        let full = virtual_style.get_blob(keys[0], 0..usize::MAX).await?;
        let range = virtual_style.get_blob(keys[0], 5..11).await?;
        let deleted = virtual_style.delete_blob(keys[0]).await?;
        let single_gone = path_style.get_blob(keys[0], 0..usize::MAX).await?.is_none();
        for key in &keys[1..] {
            virtual_style.put_blob(key, data.to_vec()).await?;
        }
        virtual_style.delete_blobs(&keys[1..]).await?;
        let mut batch_gone = true;
        for key in &keys[1..] {
            batch_gone &= path_style.get_blob(key, 0..usize::MAX).await?.is_none();
        }
        Ok(path_read.as_deref() == Some(data.as_slice())
            && full.as_deref() == Some(data.as_slice())
            && range.as_deref() == Some(&data[5..11])
            && deleted
            && single_gone
            && batch_gone)
    }
    .await;

    // Even a failed operation may have created an object.
    if !matches!(result, Ok(true)) {
        let mut cleaned = true;
        for key in keys {
            cleaned &= path_style.delete_blob(key).await.is_ok();
        }
        assert!(cleaned, "cleanup failed for an isolated test object");
    }
    assert!(result.unwrap());
}
