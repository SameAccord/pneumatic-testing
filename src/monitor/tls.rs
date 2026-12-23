//! The `tls` check: connect, read the server certificate, and report days to expiry and
//! whether this machine trusts it (with the operating system's own trust store, so an
//! internal CA installed on the server counts).
//!
//! Limitation: the handshake uses rustls, which speaks only TLS 1.2 and 1.3. A server that
//! offers only TLS 1.0 or 1.1 fails the handshake, and the check says so.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use serde::Serialize;
use serde_json::json;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::client::danger::{
    HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
};
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use tokio_rustls::rustls::{self, ClientConfig, DigitallySignedStruct, SignatureScheme};

use super::config::{Check, TlsCheck};
use super::{Outcome, Status};

/// What one handshake showed about the server's certificate.
#[derive(Debug, Clone, Serialize)]
pub struct TlsProbe {
    pub host: String,
    pub port: u16,
    /// `TLSv1_3`, `TLSv1_2`
    pub protocol: String,
    pub cipher: String,
    pub subject: String,
    pub issuer: String,
    /// Seconds since the Unix epoch.
    pub not_after: i64,
    pub days_left: f64,
    pub dns_names: Vec<String>,
    pub chain_length: usize,
    /// Why this machine does not trust the certificate; `None` when it does.
    pub verify_error: Option<String>,
}

/// Wraps the platform verifier: remembers its verdict but lets the handshake finish, so an
/// expired or untrusted certificate can still be read and reported.
#[derive(Debug)]
struct Recording {
    inner: Arc<dyn ServerCertVerifier>,
    verdict: Mutex<Option<String>>,
}

impl ServerCertVerifier for Recording {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        if let Err(e) = self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        ) {
            *self.verdict.lock().unwrap() = Some(e.to_string());
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// `https://host:port/path`, `host:port` or `host` -> (host, port).
pub fn host_port(s: &str) -> Result<(String, u16)> {
    if s.contains("://") {
        let u = url::Url::parse(s).with_context(|| format!("bad url {s:?}"))?;
        let host = u
            .host_str()
            .ok_or_else(|| anyhow!("no host in {s:?}"))?
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_string();
        return Ok((host, u.port_or_known_default().unwrap_or(443)));
    }
    if let Some((h, p)) = s.rsplit_once(':')
        && !h.contains(':')
    {
        let port = p.parse().with_context(|| format!("bad port in {s:?}"))?;
        return Ok((h.to_string(), port));
    }
    Ok((s.trim_matches(['[', ']']).to_string(), 443))
}

pub async fn probe(host: &str, port: u16, timeout: Duration) -> Result<TlsProbe> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let platform = rustls_platform_verifier::Verifier::new(provider.clone())
        .context("loading this machine's trusted certificates")?;
    let rec = Arc::new(Recording {
        inner: Arc::new(platform),
        verdict: Mutex::new(None),
    });
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(rec.clone())
        .with_no_client_auth();
    let name = ServerName::try_from(host.to_string())
        .map_err(|_| anyhow!("{host:?} is not a valid host name"))?;

    let fut = async {
        let tcp = TcpStream::connect((host, port))
            .await
            .with_context(|| format!("connecting to {host}:{port}"))?;
        TlsConnector::from(Arc::new(config))
            .connect(name, tcp)
            .await
            .map_err(|e| {
                let t = e.to_string();
                // only a version or cipher mismatch says anything about old TLS
                let hint = if t.contains("HandshakeFailure")
                    || t.contains("ProtocolVersion")
                    || t.contains("PeerIncompatible")
                {
                    " (this check speaks TLS 1.2 and 1.3; a server offering only older versions fails here)"
                } else {
                    ""
                };
                anyhow!("TLS handshake with {host}:{port} failed: {t}{hint}")
            })
    };
    let stream = tokio::time::timeout(timeout, fut).await.map_err(|_| {
        anyhow!(
            "no TLS handshake with {host}:{port} within {} s",
            timeout.as_secs()
        )
    })??;
    let (_, conn) = stream.get_ref();
    let chain = conn
        .peer_certificates()
        .ok_or_else(|| anyhow!("{host}:{port} sent no certificate"))?;
    let leaf = chain
        .first()
        .ok_or_else(|| anyhow!("{host}:{port} sent an empty certificate chain"))?;
    let (_, cert) = x509_parser::parse_x509_certificate(leaf.as_ref())
        .map_err(|e| anyhow!("could not read the certificate: {e}"))?;
    let not_after = cert.validity().not_after.timestamp();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let mut dns_names = Vec::new();
    if let Ok(Some(san)) = cert.subject_alternative_name() {
        for n in &san.value.general_names {
            match n {
                x509_parser::extensions::GeneralName::DNSName(d) => dns_names.push(d.to_string()),
                x509_parser::extensions::GeneralName::IPAddress(b) => {
                    dns_names.push(ip_text(b));
                }
                _ => {}
            }
        }
    }
    let verdict = rec.verdict.lock().unwrap().clone();
    Ok(TlsProbe {
        host: host.to_string(),
        port,
        protocol: conn
            .protocol_version()
            .map(|v| format!("{v:?}"))
            .unwrap_or_default(),
        cipher: conn
            .negotiated_cipher_suite()
            .map(|s| format!("{:?}", s.suite()))
            .unwrap_or_default(),
        subject: cert.subject().to_string(),
        issuer: cert.issuer().to_string(),
        not_after,
        days_left: (not_after - now) as f64 / 86400.0,
        dns_names,
        chain_length: chain.len(),
        verify_error: verdict,
    })
}

fn ip_text(b: &[u8]) -> String {
    match b.len() {
        4 => std::net::Ipv4Addr::new(b[0], b[1], b[2], b[3]).to_string(),
        16 => {
            let mut a = [0u8; 16];
            a.copy_from_slice(b);
            std::net::Ipv6Addr::from(a).to_string()
        }
        _ => String::new(),
    }
}

pub async fn check(c: &Check, t: &TlsCheck, limit: Duration) -> Result<Outcome> {
    let (host, port) = host_port(&t.url)?;
    let p = probe(&host, port, limit).await?;
    let days = p.days_left.floor() as i64;
    let fail = match c.on_fail {
        super::OnFail::Critical => Status::Critical,
        super::OnFail::Warning => Status::Warning,
    };
    let (status, message) = if p.days_left < 0.0 {
        (fail, format!("certificate expired {} day(s) ago", -days))
    } else if let Some(e) = &p.verify_error {
        let st = if t.allow_untrusted {
            Status::Warning
        } else {
            fail
        };
        (st, format!("certificate not trusted by this server: {e}"))
    } else if p.days_left < t.crit_days as f64 {
        (fail, format!("certificate expires in {days} day(s)"))
    } else if p.days_left < t.warn_days as f64 {
        (
            Status::Warning,
            format!("certificate expires in {days} day(s)"),
        )
    } else {
        (
            Status::Ok,
            format!("certificate valid for {days} more days, {}", p.protocol),
        )
    };
    Ok(Outcome::new(status, message).with(json!(p)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_and_port() {
        assert_eq!(
            host_port("https://a.example.test/x").unwrap(),
            ("a.example.test".into(), 443)
        );
        assert_eq!(
            host_port("https://a.example.test:8443/").unwrap(),
            ("a.example.test".into(), 8443)
        );
        assert_eq!(
            host_port("a.example.test:8443").unwrap(),
            ("a.example.test".into(), 8443)
        );
        assert_eq!(
            host_port("a.example.test").unwrap(),
            ("a.example.test".into(), 443)
        );
        assert_eq!(
            host_port("https://[::1]:9443/").unwrap(),
            ("::1".into(), 9443)
        );
    }
}
