use super::*;
use pingora_core::protocols::l4::proxy_protocol::ProxyProtocolAction;

#[test]
fn initially_disabled_socket_installs_its_handshake_callback() {
    let opts = tcp_sock_opts(&Arc::default());
    assert!(opts.proxy_protocol);
    let callback = opts.proxy_protocol_trusted_sources.unwrap();
    assert_eq!(callback.action(None).unwrap(), ProxyProtocolAction::Skip);
}
