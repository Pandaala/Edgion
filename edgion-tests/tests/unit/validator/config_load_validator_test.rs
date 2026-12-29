use super::*;

#[test]
fn validator_preserves_string_label_keys() {
    let file = Path::new("sample.yaml");
    let input = "kind: ConfigMap\nmetadata: {name: sample, labels: {0X10: hex, 16: decimal}}";
    let config = extract_metadata(file, input).unwrap();
    assert_eq!(config.name, "sample");
    assert!(!config.skip_validation);
    assert!(extract_metadata(file, &input.replace("0X10", "'16'")).is_err());
}
