use super::*;

#[test]
fn brackets_must_enclose_one_complete_ipv6_address() {
    for host in [
        "[invalid]",
        "[]",
        "a[b]",
        "a[::1]",
        "[::1]suffix",
        "[abc]",
        "[1:2:3]",
        "[127.0.0.1]",
        "[v1.host]",
        "[fe80::1%eth0]",
        "[fe80::1%25eth0]",
    ] {
        for value in [host.to_owned(), format!("{host}:80")] {
            assert!(!is_valid_host_authority(&value), "{value}");
            assert!(strict_header_authority(&value).is_none(), "{value}");
        }
    }
}

#[test]
fn both_policies_preserve_addresses_and_enforce_port_bounds() {
    for host in [
        "localhost",
        "api.example.",
        "127.0.0.1",
        "[::]",
        "[2001:db8::1]",
        "[::ffff:192.0.2.1]",
    ] {
        for suffix in ["", ":1", ":65535"] {
            let value = format!("{host}{suffix}");
            assert!(is_valid_host_authority(&value), "{value}");
            assert_eq!(strict_header_authority(&value).unwrap().as_str(), value);
        }
        for value in [
            format!("user@{host}"),
            format!("{host}:"),
            format!("{host}:0"),
            format!("{host}:+80"),
            format!("{host}:65536"),
        ] {
            assert!(!is_valid_host_authority(&value), "{value}");
            assert!(strict_header_authority(&value).is_none(), "{value}");
        }
    }
}

#[test]
fn registered_names_need_not_be_dns_names() {
    for value in ["api,west.example:8443", "service_name"] {
        assert!(is_valid_host_authority(value));
        assert!(strict_header_authority(value).is_none());
    }
}
