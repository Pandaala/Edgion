use super::*;

#[tokio::test]
async fn bounded_file_reader_accepts_exact_limit() {
    let expected = vec![b'x'; 32];
    let actual = read_open_file_bounded(std::io::Cursor::new(expected.clone()), 32, 32)
        .await
        .expect("a file exactly at the cap is accepted");
    assert_eq!(actual, expected);
}

#[tokio::test]
async fn bounded_file_reader_rejects_actual_bytes_over_metadata_hint() {
    // The initial capacity represents a metadata length observed before a
    // concurrent writer grew the already-open file. The read limit remains
    // authoritative and detects the extra byte.
    let error = read_open_file_bounded(std::io::Cursor::new(vec![b'x'; 33]), 32, 32)
        .await
        .unwrap_err();
    assert!(matches!(error, BoundedFileReadError::TooLarge));
}

#[tokio::test]
async fn file_fetch_fast_rejects_sparse_metadata_over_limit() {
    let file = tempfile::tempfile().unwrap();
    file.set_len(MAX_MODULE_BYTES as u64 + 1).unwrap();
    assert_eq!(
        read_module(tokio::fs::File::from_std(file)).await.unwrap_err(),
        module_too_large_error()
    );
}

#[cfg(unix)]
#[test]
fn file_source_stays_beneath_the_operator_directory() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("wasm");
    std::fs::create_dir_all(root.join("nested")).unwrap();
    let module = root.join("nested/demo.wasm");
    std::fs::write(&module, b"test").unwrap();
    symlink(&module, root.join("alias")).unwrap();
    symlink(root.join("nested"), root.join("redirect")).unwrap();
    assert!(open_module(tmp.path(), "nested/demo.wasm").is_ok());
    for path in [
        "",
        "nested",
        "alias",
        "redirect/demo.wasm",
        "../wasm/nested/demo.wasm",
        module.to_str().unwrap(),
    ] {
        assert!(open_module(tmp.path(), path).is_err(), "{path}");
    }
    std::fs::rename(&root, tmp.path().join("moved")).unwrap();
    symlink(tmp.path().join("moved"), root).unwrap();
    assert!(open_module(tmp.path(), "nested/demo.wasm").is_err());
}
