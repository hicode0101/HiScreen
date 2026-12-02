//! Self-signed TLS material for the viewer server.
//!
//! WebCodecs (the viewer's H.264 hard decode path) is a secure-context-only
//! API: browsers only expose `VideoDecoder` on HTTPS or localhost. The server
//! therefore serves TLS with a certificate generated at startup, covering the
//! machine's primary LAN address plus loopback. The browser will show its
//! "certificate not trusted" warning on first visit (self-signed by design —
//! there is no CA to chain to); after the user's one-click override the page
//! is a secure context and WebCodecs works.

use std::net::{IpAddr, Ipv4Addr};

use base64::Engine as _;
use rcgen::{CertificateParams, KeyPair, SanType};
use rustls::pki_types::{
    CertificateDer, PrivateKeyDer, PrivatePkcs1KeyDer, PrivatePkcs8KeyDer, PrivateSec1KeyDer,
};

/// Generate a fresh self-signed certificate + PKCS#8 private key (DER).
///
/// Regenerated on every server start on purpose: nothing trusts it, so
/// persisting it would only add file management without any benefit.
pub fn self_signed_cert() -> Result<(Vec<u8>, Vec<u8>), String> {
    // DNS name handled by `new`; IP SANs appended (Chrome only looks at SANs).
    let mut params = CertificateParams::new(vec!["localhost".to_string()])
        .map_err(|e| format!("证书参数构建失败: {e}"))?;
    params.subject_alt_names.push(SanType::IpAddress(IpAddr::V4(
        Ipv4Addr::new(127, 0, 0, 1),
    )));
    if let Some(ip) = crate::server::primary_ip() {
        params.subject_alt_names.push(SanType::IpAddress(ip));
    }
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "HiScreen");
    // A stable 10-year window keeps the override memorable; validity length
    // is not policed for self-signed certs the user accepts manually.
    params.not_before = rcgen::date_time_ymd(2024, 1, 1);
    params.not_after = rcgen::date_time_ymd(2036, 1, 1);

    let key = KeyPair::generate().map_err(|e| format!("私钥生成失败: {e}"))?;
    let cert = params
        .self_signed(&key)
        .map_err(|e| format!("证书签发失败: {e}"))?;
    Ok((cert.der().to_vec(), key.serialize_der()))
}

/// Extract every `-----BEGIN <label>-----` block's DER payload from PEM
/// text. Whitespace inside the base64 body is tolerated (line wrapping).
fn parse_pem_blocks(text: &str, want: &str) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let begin = format!("-----BEGIN {want}-----");
    let end = format!("-----END {want}-----");
    let mut body = String::new();
    let mut inside = false;
    for line in text.lines() {
        let line = line.trim();
        if !inside {
            if line == begin {
                inside = true;
                body.clear();
            }
        } else if line == end {
            if let Ok(der) = base64::engine::general_purpose::STANDARD.decode(body.chars().filter(|c| !c.is_whitespace()).collect::<String>()) {
                out.push(der);
            }
            inside = false;
        } else {
            body.push_str(line);
        }
    }
    out
}

/// Load a domain certificate (PEM) + private key (PEM) from disk so the
/// viewer page can be served with a CA-signed certificate — no browser
/// warning. The cert file may hold the full chain (leaf first, like
/// Let's Encrypt's fullchain.pem); key formats PKCS#8 / PKCS#1 / SEC1 all
/// map to rustls' key types.
pub fn from_pem_files(cert_path: &str, key_path: &str) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>), String> {
    let cert_text = std::fs::read_to_string(cert_path)
        .map_err(|e| format!("读取证书失败 {cert_path}: {e}"))?;
    let key_text = std::fs::read_to_string(key_path)
        .map_err(|e| format!("读取私钥失败 {key_path}: {e}"))?;

    let ders = parse_pem_blocks(&cert_text, "CERTIFICATE");
    let pkcs8 = parse_pem_blocks(&key_text, "PRIVATE KEY");
    let pkcs1 = parse_pem_blocks(&key_text, "RSA PRIVATE KEY");
    let sec1 = parse_pem_blocks(&key_text, "EC PRIVATE KEY");
    let key = if let Some(der) = pkcs8.into_iter().next() {
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(der))
    } else if let Some(der) = pkcs1.into_iter().next() {
        PrivateKeyDer::Pkcs1(PrivatePkcs1KeyDer::from(der))
    } else if let Some(der) = sec1.into_iter().next() {
        PrivateKeyDer::Sec1(PrivateSec1KeyDer::from(der))
    } else {
        return Err(format!("私钥文件 {key_path} 中未找到 PEM 私钥块（支持 PKCS#8 / PKCS#1 / SEC1）"));
    };

    if ders.is_empty() {
        return Err(format!("证书文件 {cert_path} 中未找到 PEM 证书块"));
    }
    Ok((
        ders.into_iter().map(CertificateDer::from).collect(),
        key,
    ))
}

#[cfg(test)]
mod tls_tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn pem_parser_roundtrips_der_and_ignores_other_blocks() {
        let (cert, key) = self_signed_cert().expect("generate");
        let b64 = |der: &[u8]| base64::engine::general_purpose::STANDARD.encode(der);
        // A realistic PEM: unrelated block first, wrapped base64 lines, the
        // certificate, and a trailing comment — only the requested label's
        // DER comes out, byte-identical.
        let pem = format!(
            "-----BEGIN TRAILER-----\n{}\n-----END TRAILER-----\n\
             Full chain, leaf first\n\
             -----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n\
             -----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            b64(b"not a cert"),
            b64(&cert),
            b64(&key),
        );
        let certs = parse_pem_blocks(&pem, "CERTIFICATE");
        assert_eq!(certs.len(), 1);
        assert_eq!(certs[0], cert);
        assert!(parse_pem_blocks(&pem, "RSA PRIVATE KEY").is_empty());
        let keys = parse_pem_blocks(&pem, "PRIVATE KEY");
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0], key);
    }

    /// End-to-end: PEM files written like a real domain certificate pair
    /// load into rustls-usable material (via a temp dir, no fixtures).
    #[test]
    fn pem_files_load_into_rustls_material() {
        let dir = std::env::temp_dir().join(format!("hiscreen-tls-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("tmpdir");
        let (cert, key) = self_signed_cert().expect("generate");
        let b64 = |der: &[u8]| base64::engine::general_purpose::STANDARD.encode(der);
        let cert_pem = format!("-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n", b64(&cert));
        let key_pem = format!("-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n", b64(&key));
        let cert_path = dir.join("fullchain.pem");
        let key_path = dir.join("privkey.pem");
        std::fs::write(&cert_path, &cert_pem).expect("write cert");
        std::fs::write(&key_path, &key_pem).expect("write key");

        let (certs, key) = from_pem_files(
            cert_path.to_str().expect("utf8 path"),
            key_path.to_str().expect("utf8 path"),
        )
        .expect("load pem files");
        assert_eq!(certs.len(), 1);
        assert_eq!(certs[0].as_ref(), &cert[..]);

        let provider = Arc::new(rustls::crypto::ring::default_provider());
        rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("protocol versions")
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .expect("rustls must accept the PEM-loaded material");

        std::fs::remove_dir_all(&dir).ok();
    }
}
