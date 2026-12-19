//! `bootstrap --cafile`: a fake server over TLS with a self-signed certificate is trusted through the CA file and through
//! nothing else.

mod common;
use common::run;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::thread;

fn server(key_der: Vec<u8>, cert_der: Vec<u8>) -> u16 {
    let provider = rustls::crypto::aws_lc_rs::default_provider();
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![rustls::pki_types::CertificateDer::from(cert_der)],
            rustls::pki_types::PrivateKeyDer::try_from(key_der).unwrap(),
        )
        .unwrap();
    let config = Arc::new(config);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for tcp in listener.incoming().flatten() {
            let cfg = config.clone();
            thread::spawn(move || {
                let mut conn = rustls::ServerConnection::new(cfg).unwrap();
                let mut tcp = tcp;
                let mut tls = rustls::Stream::new(&mut conn, &mut tcp);
                let mut buf = [0u8; 4096];
                // one request per connection: read what arrived, answer a cache that is as declared
                let Ok(n) = tls.read(&mut buf) else { return };
                if n == 0 {
                    return;
                }
                let body = r#"{"is_public": true, "priority": 41, "retention_period": {"Period": 1209600}, "public_key": "ci:abc"}"#;
                let _ = tls.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
                tls.conn.send_close_notify();
                let _ = tls.flush();
            });
        }
    });
    port
}

#[test]
fn a_self_signed_server_is_trusted_through_the_ca_file_only() {
    let key =
        rcgen::generate_simple_self_signed(vec!["localhost".to_owned(), "127.0.0.1".to_owned()])
            .unwrap();
    let pem = key.cert.pem();
    let port = server(key.signing_key.serialize_der(), key.cert.der().to_vec());
    let dir = tempfile::tempdir().unwrap();
    let (token, list, ca) = (
        dir.path().join("token"),
        dir.path().join("caches.json"),
        dir.path().join("ca.pem"),
    );
    fs::write(&token, "tok\n").unwrap();
    fs::write(
        &list,
        r#"{"caches": [{"name": "ci", "public": true, "retentionDays": 14, "priority": 41}]}"#,
    )
    .unwrap();
    fs::write(&ca, &pem).unwrap();
    let url = format!("https://127.0.0.1:{port}");
    let args = |extra: &[&str]| -> Vec<String> {
        let mut v: Vec<String> = [
            "bootstrap",
            "--url",
            &url,
            "--token-file",
            token.to_str().unwrap(),
            "--caches",
            list.to_str().unwrap(),
            "--wait",
            "0",
        ]
        .map(str::to_owned)
        .to_vec();
        v.extend(extra.iter().map(|s| (*s).to_owned()));
        v
    };
    let with: Vec<String> = args(&["--cafile", ca.to_str().unwrap()]);
    let o = run(
        &with.iter().map(String::as_str).collect::<Vec<_>>(),
        &[],
        None,
        "",
    );
    assert_eq!(
        (o.code, o.out.as_str()),
        (0, "celler-bootstrap: ci is as declared\n"),
        "{}",
        o.err
    );
    // without the CA file the certificate is not trusted: the server "does not answer" (exit 1)
    let without = args(&[]);
    let o = run(
        &without.iter().map(String::as_str).collect::<Vec<_>>(),
        &[(
            "SSL_CERT_FILE",
            dir.path().join("none").to_string_lossy().into_owned(),
        )],
        None,
        "",
    );
    assert_eq!(o.code, 1, "{}", o.out);
    assert!(o.err.contains("the server does not answer"), "{}", o.err);
}
