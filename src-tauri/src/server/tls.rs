//! TLS material for the viewer server: the persisted self-signed
//! certificate (default) and a custom PEM pair (domain certificate).
//!
//! WebCodecs (the viewer's H.264 hard decode path) is a secure-context-only
//! API: browsers only expose `VideoDecoder` on HTTPS or localhost. The
//! server therefore serves TLS. The self-signed certificate is generated on
//! first use and kept in the app data directory, so it stays the same across
//! launches: browsers show their one-click "certificate not trusted"
//! override on the first visit, and a viewer who wants rid of it can trust
//! this one certificate for good. A custom CA-signed pair removes the
//! warning for everyone.

use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::sync::Arc;

use base64::Engine as _;
use rcgen::{CertificateParams, KeyPair, SanType};
use rustls::pki_types::{
    CertificateDer, PrivateKeyDer, PrivatePkcs1KeyDer, PrivatePkcs8KeyDer, PrivateSec1KeyDer,
};
use serde::{Deserialize, Serialize};

use crate::server::TlsSource;

/// File (in the app data directory) the self-signed certificate is kept in
/// between launches.
pub const SELF_SIGNED_STORE: &str = "self-signed.json";

/// On-disk form of the self-signed pair: DER bytes in base64 plus the IP
/// SANs the certificate was issued for.
#[derive(Serialize, Deserialize)]
struct StoredCert {
    v: u8,
    ips: Vec<String>,
    cert: String,
    key: String,
}

/// IP SANs a fresh certificate covers: loopback plus the default-route
/// address, when there is one.
fn sans(primary: Option<IpAddr>) -> Vec<IpAddr> {
    let mut ips = vec![IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))];
    if let Some(ip) = primary {
        ips.push(ip);
    }
    ips
}

/// Self-signed certificate + PKCS#8 private key (DER).
///
/// Without `store` the pair is generated for this run only. With `store` it
/// is loaded from there and reused across launches, so viewers can trust the
/// certificate once instead of overriding the warning after every restart.
/// It is regenerated (and stored again) when the file is missing or
/// unusable, or when `primary` is an address the stored certificate does not
/// cover — the host moved to another IP, and the old certificate would not
/// match the new URL anyway.
pub fn self_signed_cert(
    store: Option<&Path>,
    primary: Option<IpAddr>,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    if let Some(path) = store {
        if let Some(pair) = load_stored(path, primary) {
            return Ok(pair);
        }
    }
    let (cert, key) = generate(primary)?;
    if let Some(path) = store {
        let stored = StoredCert {
            v: 1,
            ips: sans(primary).iter().map(|ip| ip.to_string()).collect(),
            cert: b64(&cert),
            key: b64(&key),
        };
        // Not being able to persist is not fatal: the pair is valid for
        // this run, it just will not be reused next time.
        if let Ok(json) = serde_json::to_vec(&stored) {
            let _ = crate::config::write_atomic(path, &json);
        }
    }
    Ok((cert, key))
}

fn b64(der: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(der)
}

/// The stored pair, when it exists, still covers `primary`, and really is a
/// working certificate / key pair (validated by building a server config,
/// which is what the TLS handshake will need anyway).
fn load_stored(path: &Path, primary: Option<IpAddr>) -> Option<(Vec<u8>, Vec<u8>)> {
    let stored: StoredCert = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    if stored.v != 1 {
        return None;
    }
    if let Some(ip) = primary {
        if !stored.ips.iter().any(|s| s.parse::<IpAddr>().ok() == Some(ip)) {
            return None;
        }
    }
    let cert = base64::engine::general_purpose::STANDARD
        .decode(&stored.cert)
        .ok()?;
    let key = base64::engine::general_purpose::STANDARD
        .decode(&stored.key)
        .ok()?;
    server_config(
        vec![CertificateDer::from(cert.clone())],
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.clone())),
    )
    .ok()?;
    Some((cert, key))
}

/// Issue a fresh certificate covering localhost, 127.0.0.1 and `primary`.
fn generate(primary: Option<IpAddr>) -> Result<(Vec<u8>, Vec<u8>), String> {
    // DNS name handled by `new`; IP SANs appended (Chrome only looks at SANs).
    let mut params = CertificateParams::new(vec!["localhost".to_string()])
        .map_err(|e| format!("证书参数构建失败: {e}"))?;
    for ip in sans(primary) {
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

/// Load and validate the material a `TlsSource` points to. Every failure —
/// unreadable file, unparsable PEM, a certificate that does not match its
/// private key, a key type the TLS stack cannot use — surfaces here, before
/// anything binds a port, so a running server is never swapped for a
/// broken one.
pub fn load_material(
    source: &TlsSource,
) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>), String> {
    match source {
        TlsSource::SelfSigned { store } => {
            let (cert, key) = self_signed_cert(store.as_deref(), crate::server::primary_ip())?;
            Ok((
                vec![CertificateDer::from(cert)],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key)),
            ))
        }
        TlsSource::Pem { cert_path, key_path } => from_pem_files(cert_path, key_path)
            .map_err(|e| format!("自定义 TLS 证书加载失败: {e}")),
    }
}

/// Build the TLS server configuration from validated material. This is also
/// where a mismatched certificate / key pair is caught (`with_single_cert`
/// refuses it), which is why it runs synchronously in `server::prepare`.
pub fn server_config(
    certs: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> Result<rustls::ServerConfig, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS 协议版本配置失败: {e}"))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| format!("证书与私钥不匹配或密钥类型不受支持: {e}"))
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
/// map to rustls' key types. Parsing only: the pair is validated as a whole
/// by [`server_config`].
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
    use std::path::PathBuf;

    /// Fresh temp directory per test (unique per process, removed at the end).
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hiscreen-tls-test-{}-{}", std::process::id(), name));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("tmpdir");
        dir
    }

    fn ip(n: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, n))
    }

    #[test]
    fn pem_parser_roundtrips_der_and_ignores_other_blocks() {
        let (cert, key) = self_signed_cert(None, Some(ip(9))).expect("generate");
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
        let dir = scratch("pem");
        let (cert, key) = self_signed_cert(None, None).expect("generate");
        let cert_pem = format!("-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n", b64(&cert));
        let key_pem = format!("-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n", b64(&key));
        let cert_path = dir.join("fullchain.pem");
        let key_path = dir.join("privkey.pem");
        std::fs::write(&cert_path, &cert_pem).expect("write cert");
        std::fs::write(&key_path, &key_pem).expect("write key");

        let (certs, key) = load_material(&TlsSource::Pem {
            cert_path: cert_path.to_str().expect("utf8 path").into(),
            key_path: key_path.to_str().expect("utf8 path").into(),
        })
        .expect("load pem files");
        assert_eq!(certs.len(), 1);
        assert_eq!(certs[0].as_ref(), &cert[..]);
        server_config(certs, key).expect("rustls must accept the PEM-loaded material");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A certificate paired with some other private key — the classic
    /// wrong-file mistake — is refused while preparing the server, never
    /// after it reports "started".
    #[test]
    fn mismatched_pair_is_rejected() {
        let (cert_a, _key_a) = self_signed_cert(None, None).expect("a");
        let (_cert_b, key_b) = self_signed_cert(None, None).expect("b");
        assert!(server_config(
            vec![CertificateDer::from(cert_a)],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_b)),
        )
        .is_err());
        // Garbage bytes are refused too, not just mismatches.
        assert!(server_config(
            vec![CertificateDer::from(vec![1, 2, 3])],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(vec![4, 5, 6])),
        )
        .is_err());
    }

    /// With a store path the same certificate comes back on every call and
    /// across "launches" — the property that lets a viewer trust it once.
    #[test]
    fn self_signed_is_persisted_and_reused() {
        let dir = scratch("persist");
        let path = dir.join(SELF_SIGNED_STORE);
        let (c1, k1) = self_signed_cert(Some(&path), Some(ip(10))).expect("first launch");
        assert!(path.exists(), "the pair must be stored");
        let (c2, k2) = self_signed_cert(Some(&path), Some(ip(10))).expect("second launch");
        assert_eq!(c1, c2, "certificate must be stable across launches");
        assert_eq!(k1, k2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The host moved to another IP: the stored certificate no longer
    /// matches the URL viewers use, so a new one is issued (and then kept).
    #[test]
    fn self_signed_regenerates_when_the_address_changes() {
        let dir = scratch("reip");
        let path = dir.join(SELF_SIGNED_STORE);
        let (c1, _) = self_signed_cert(Some(&path), Some(ip(10))).expect("old ip");
        let (c2, _) = self_signed_cert(Some(&path), Some(ip(11))).expect("new ip");
        assert_ne!(c1, c2, "a new address needs a new certificate");
        let (c3, _) = self_signed_cert(Some(&path), Some(ip(11))).expect("new ip again");
        assert_eq!(c2, c3, "…which is then stable again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A missing, corrupt or truncated store just yields a fresh pair.
    #[test]
    fn unusable_store_is_regenerated() {
        let dir = scratch("corrupt");
        let path = dir.join(SELF_SIGNED_STORE);
        for junk in ["", "{not json", "{\"v\":1,\"ips\":[\"192.168.1.10\"],\"cert\":\"!!!\",\"key\":\"\"}"] {
            std::fs::write(&path, junk).expect("write junk");
            let (cert, key) = self_signed_cert(Some(&path), Some(ip(10))).expect("recovers");
            // And the store is a valid one afterwards.
            let stored: StoredCert = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(stored.cert, b64(&cert));
            assert_eq!(stored.key, b64(&key));
        }
        // A store whose certificate does not match its key is not trusted.
        let (cert, _) = self_signed_cert(None, None).unwrap();
        let (_, key) = self_signed_cert(None, None).unwrap();
        std::fs::write(&path, serde_json::to_vec(&StoredCert { v: 1, ips: vec![ip(10).to_string()], cert: b64(&cert), key: b64(&key) }).unwrap()).unwrap();
        let (c2, _) = self_signed_cert(Some(&path), Some(ip(10))).expect("recovers");
        assert_ne!(c2, cert, "mismatched stored pair must be replaced");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
