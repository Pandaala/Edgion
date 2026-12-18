use super::*;

#[test]
fn required_san_accepts_only_positive_handshake_evidence() {
    let mut ctx = EdgionHttpContext::default();
    let mut result = BackendSanValidationResult {
        passed: true,
        reason: "test",
    };
    require_backend_san(Some(&result), &mut ctx).unwrap();
    result.passed = false;
    for evidence in [Some(&result), None] {
        let error = require_backend_san(evidence, &mut ctx).unwrap_err();
        assert_eq!(error.etype(), &pingora_core::ErrorType::InvalidCert);
    }
}
