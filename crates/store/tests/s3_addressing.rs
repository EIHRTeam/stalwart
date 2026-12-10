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
