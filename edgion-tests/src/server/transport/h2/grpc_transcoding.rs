//! Native gRPC response fixtures for the REST transcoder suite.
use base64::{engine::general_purpose::STANDARD, Engine};
use bytes::Bytes;
use h2::server::SendResponse;
use prost::Message;

#[derive(Message)]
struct RpcStatus {
    #[prost(int32, tag = "1")]
    code: i32,
    #[prost(string, tag = "2")]
    message: String,
    #[prost(message, repeated, tag = "3")]
    details: Vec<prost_types::Any>,
}

pub(crate) fn binary_status(mode: &str) -> Bytes {
    let mut status = RpcStatus {
        code: 3,
        message: "Invalid field".into(),
        details: Vec::new(),
    };
    match mode {
        // Five bytes of protobuf framing leave 6139 message bytes at 8 KiB base64.
        "large-status" => status.message = "x".repeat(6139),
        "oversized-status" => status.message = "x".repeat(6140),
        _ => {
            let name = if mode == "unknown-detail" {
                "Unknown"
            } else {
                "HelloRequest"
            };
            status.details.push(prost_types::Any {
                type_url: format!("type.googleapis.com/test.{name}"),
                value: crate::HelloRequest { name: "email".into() }.encode_to_vec(),
            });
        }
    }
    status.encode_to_vec().into()
}

pub(super) fn respond(respond: &mut SendResponse<Bytes>, mode: &str, streaming: bool) {
    if mode.starts_with("header-only-") {
        let mut response = http::Response::builder()
            .status(200)
            .header("content-type", "application/grpc+proto");
        if mode != "header-only-missing" {
            response = response.header("grpc-status", if mode == "header-only-error" { "7" } else { "invalid" });
        }
        let _ = respond.send_response(response.body(()).unwrap(), true);
        return;
    }
    let response = http::Response::builder()
        .status(200)
        .header("content-type", "application/grpc+proto")
        .body(())
        .unwrap();
    let Ok(mut send) = respond.send_response(response, false) else {
        return;
    };
    if matches!(
        mode,
        "trailer-error" | "binary-probe" | "unknown-detail" | "large-status" | "oversized-status"
    ) {
        let mut trailers = http::HeaderMap::new();
        trailers.insert("grpc-status", "3".parse().unwrap());
        trailers.insert("grpc-message", "Invalid%20email".parse().unwrap());
        if mode != "trailer-error" {
            trailers.insert(
                "grpc-status-details-bin",
                STANDARD.encode(binary_status(mode)).parse().unwrap(),
            );
        }
        let _ = send.send_trailers(trailers);
        return;
    }
    let payload: &[u8] = if streaming { &[8, 1] } else { &[10, 2, b'o', b'k'] };
    let mut frame = vec![u8::from(mode == "compressed")];
    let len = if mode == "truncated" {
        payload.len() + 1
    } else {
        payload.len()
    };
    frame.extend_from_slice(&(len as u32).to_be_bytes());
    frame.extend_from_slice(payload);
    let eos = matches!(mode, "missing-status" | "truncated");
    if send.send_data(Bytes::from(frame), eos).is_err() || eos {
        return;
    }
    let mut trailers = http::HeaderMap::new();
    let status = match mode {
        "bad-status" => "invalid",
        "error-status" => "7",
        _ => "0",
    };
    trailers.insert("grpc-status", status.parse().unwrap());
    trailers.insert("grpc-message", "private fixture detail".parse().unwrap());
    let _ = send.send_trailers(trailers);
}
