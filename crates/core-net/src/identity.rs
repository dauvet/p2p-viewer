use anyhow::{bail, ensure, Context, Result};
use quinn::{crypto::rustls::QuicClientConfig, ClientConfig, Endpoint, ServerConfig};
use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::Path,
    sync::Arc,
};

fn fingerprint(der: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, der)
        .as_ref()
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

pub(crate) fn create(path: &Path, data: &[u8]) -> Result<()> {
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut f = options.write(true).create_new(true).open(path)?;
    f.write_all(data)?;
    f.sync_all()?;
    Ok(())
}

pub fn host(dir: &Path, port: u16) -> Result<(Endpoint, String)> {
    let (cfg, hash) = server_config(dir)?;
    Ok((Endpoint::server(cfg, ([0, 0, 0, 0], port).into())?, hash))
}

pub(crate) fn server_config(dir: &Path) -> Result<(ServerConfig, String)> {
    fs::create_dir_all(dir)?;
    let cert = dir.join("host.der");
    let key = dir.join("host.pk8");
    if !cert.try_exists()? && !key.try_exists()? {
        let pair = rcgen::generate_simple_self_signed(vec!["p2pviewer.local".into()])?;
        create(&key, &pair.key_pair.serialize_der())?;
        create(&cert, pair.cert.der())?;
    }
    let der = fs::read(cert)?;
    let hash = fingerprint(&der);
    let mut cfg = ServerConfig::with_single_cert(
        vec![CertificateDer::from(der)],
        PrivatePkcs8KeyDer::from(fs::read(key)?).into(),
    )?;
    cfg.transport_config(transport());
    Ok((cfg, hash))
}

fn transport() -> Arc<quinn::TransportConfig> {
    let mut cfg = quinn::TransportConfig::default();
    #[cfg(windows)]
    cfg.enable_segmentation_offload(false);
    cfg.max_idle_timeout(Some(std::time::Duration::from_secs(75).try_into().unwrap()))
        .keep_alive_interval(Some(std::time::Duration::from_secs(5)));
    Arc::new(cfg)
}

// Self-signed hosts have no public CA. Rustls still verifies proof of key
// ownership. The CLI checks the first fingerprint before disclosing the PIN.
#[derive(Debug)]
struct Tofu(Option<String>);
impl ServerCertVerifier for Tofu {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if self.0.as_ref().is_some_and(|pin| pin != &fingerprint(cert)) {
            return Err(rustls::Error::General(
                "host SHA-256 fingerprint changed".into(),
            ));
        }
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("TLS 1.3 required".into()))
    }
    fn verify_tls13_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        sig: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            msg,
            cert,
            sig,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

pub(crate) fn client(ep: &mut Endpoint, path: &Path) -> Result<bool> {
    let pin = match fs::read_to_string(path) {
        Ok(s) => {
            ensure!(
                s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()),
                "invalid fingerprint file"
            );
            Some(s)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => bail!(e),
    };
    let first = pin.is_none();
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13])?
    .dangerous()
    .with_custom_certificate_verifier(Arc::new(Tofu(pin)))
    .with_no_client_auth();
    let mut cfg = ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
    cfg.transport_config(transport());

    ep.set_default_client_config(cfg);
    Ok(first)
}

pub(crate) fn peer(c: &quinn::Connection) -> Result<String> {
    let certs = c
        .peer_identity()
        .and_then(|id| id.downcast::<Vec<CertificateDer<'static>>>().ok())
        .context("missing certificate chain")?;
    Ok(fingerprint(certs.first().context("empty chain")?))
}
