use super::hex;
use axum_server::tls_rustls::RustlsConfig;
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, GeneralSubtree, IsCa,
    Issuer, KeyPair, KeyUsagePurpose, NameConstraints,
};
use rustls::{
    ServerConfig,
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, pem::PemObject},
};
use std::{
    env, fs,
    io::{self, Write},
    net::Ipv4Addr,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tempfile::NamedTempFile;
use time::{Duration as Days, OffsetDateTime};

const BUNDLE: &str = "authority.pem";
const EXPORT: &str = "pis-local-ca.cer";

#[derive(Clone)]
pub(crate) struct LocalCa {
    pub certificate: PathBuf,
    pub fingerprint: String,
}

pub(super) fn load(
    ip: Ipv4Addr,
    cert: Option<String>,
    key: Option<String>,
) -> io::Result<(RustlsConfig, Option<LocalCa>)> {
    match (cert, key) {
        (Some(cert), Some(key)) => {
            let chain = CertificateDer::pem_file_iter(cert)
                .map_err(io::Error::other)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(io::Error::other)?;
            let key = PrivateKeyDer::from_pem_file(key).map_err(io::Error::other)?;
            Ok((RustlsConfig::from_config(server_config(chain, key)?), None))
        }
        (None, None) => {
            let ca = prepare_ca(&state_dir()?)?;
            Ok((RustlsConfig::from_config(ca.config(ip)?), Some(ca)))
        }
        _ => Err(io::Error::other(
            "set both PIS_WEB_CERT and PIS_WEB_KEY, or neither",
        )),
    }
}

fn state_dir() -> io::Result<PathBuf> {
    let root = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::home_dir().map(|home| home.join(".local/state")))
        .ok_or_else(|| io::Error::other("no home directory for the local web CA"))?;
    Ok(root.join("pis/web"))
}

fn fingerprint(cert: &CertificateDer<'_>) -> String {
    hex(ring::digest::digest(&ring::digest::SHA256, cert.as_ref()).as_ref())
}

fn prepare_ca(dir: &Path) -> io::Result<LocalCa> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() || meta.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::other(format!(
            "local CA directory must be private: {}",
            dir.display()
        )));
    }
    let bundle = dir.join(BUNDLE);
    let certificate = dir.join(EXPORT);
    match fs::symlink_metadata(&bundle) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if fs::symlink_metadata(&certificate).is_ok() && !bundle.is_file() {
                return Err(io::Error::other(format!(
                    "local CA key is missing: {}",
                    bundle.display()
                )));
            }
            let (root, key) = create_ca()?;
            let pem = format!("{}{}", root.pem(), key.serialize_pem());
            match write_temp(dir, pem.as_bytes())?.persist_noclobber(&bundle) {
                Ok(_) => {}
                Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.error),
            }
        }
        Err(error) => return Err(error),
        Ok(_) => {}
    }
    let root = authority(&bundle)?.0;
    // This export contains only the DER certificate, never the private bundle.
    let current_export = fs::symlink_metadata(&certificate).is_ok_and(|info| info.is_file())
        && fs::read(&certificate).is_ok_and(|bytes| bytes == root.as_ref());
    if !current_export {
        write_temp(dir, root.as_ref())?
            .persist(&certificate)
            .map_err(|error| error.error)?;
    }
    Ok(LocalCa {
        certificate,
        fingerprint: fingerprint(&root),
    })
}

fn write_temp(dir: &Path, bytes: &[u8]) -> io::Result<NamedTempFile> {
    let mut file = NamedTempFile::new_in(dir)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    Ok(file)
}

fn authority(path: &Path) -> io::Result<(CertificateDer<'static>, KeyPair)> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::other(format!(
            "local CA key file must be private: {}",
            path.display()
        )));
    }
    let data = fs::read(path)?;
    let root = CertificateDer::from_pem_slice(&data).map_err(io::Error::other)?;
    let key = PrivateKeyDer::from_pem_slice(&data).map_err(io::Error::other)?;
    Ok((root, KeyPair::try_from(&key).map_err(io::Error::other)?))
}

fn create_ca() -> io::Result<(rcgen::Certificate, KeyPair)> {
    let mut params = CertificateParams::default();
    let now = OffsetDateTime::now_utc();
    params.not_before = now - Days::days(1);
    params.not_after = now + Days::days(3650);
    params
        .distinguished_name
        .push(DnType::CommonName, "pis Local Web CA");
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let mut permitted = vec![GeneralSubtree::DnsName("pis.invalid".into())];
    permitted.extend(
        [
            "10.0.0.0/8",
            "172.16.0.0/12",
            "192.168.0.0/16",
            "127.0.0.0/8",
            "169.254.0.0/16",
        ]
        .map(|cidr| GeneralSubtree::IpAddress(cidr.parse().expect("valid local subnet"))),
    );
    params.name_constraints = Some(NameConstraints {
        permitted_subtrees: permitted,
        excluded_subtrees: Vec::new(),
    });
    let key = KeyPair::generate().map_err(io::Error::other)?;
    Ok((params.self_signed(&key).map_err(io::Error::other)?, key))
}

impl LocalCa {
    fn leaf(&self, ip: Ipv4Addr) -> io::Result<(CertificateDer<'static>, PrivateKeyDer<'static>)> {
        let bundle = self.certificate.with_file_name(BUNDLE);
        let (root, key) = authority(&bundle)?;
        if self.fingerprint != fingerprint(&root) {
            return Err(io::Error::other(
                "the local CA changed while the web server was running",
            ));
        }
        let issuer = Issuer::from_ca_cert_der(&root, key).map_err(io::Error::other)?;
        let mut params = CertificateParams::new(vec![ip.to_string()]).map_err(io::Error::other)?;
        let now = OffsetDateTime::now_utc();
        params.not_before = now - Days::days(1);
        params.not_after = now + Days::days(30);
        params
            .distinguished_name
            .push(DnType::CommonName, "pis Web");
        params.use_authority_key_identifier_extension = true;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        let key = KeyPair::generate().map_err(io::Error::other)?;
        let cert = params.signed_by(&key, &issuer).map_err(io::Error::other)?;
        Ok((
            cert.der().clone(),
            PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        ))
    }

    fn config(&self, ip: Ipv4Addr) -> io::Result<Arc<ServerConfig>> {
        let (cert, key) = self.leaf(ip)?;
        server_config(vec![cert], key)
    }

    pub(super) async fn renew(self, tls: RustlsConfig, ip: Ipv4Addr) {
        let mut days = 7;
        loop {
            tokio::time::sleep(Duration::from_secs(days * 24 * 60 * 60)).await;
            days = match self.config(ip) {
                Ok(config) => {
                    tls.reload_from_config(config);
                    7
                }
                Err(_) => 1, // Keep the working certificate and retry before it expires.
            };
        }
    }
}

fn server_config(
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> io::Result<Arc<ServerConfig>> {
    #[allow(
        deprecated,
        reason = "Keep the ring TLS backend buildable without an AWS-LC toolchain"
    )]
    let provider = rustls::crypto::ring::default_provider();
    let config = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .map_err(io::Error::other)?;
    Ok(Arc::new(config))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::{
        RootCertStore,
        client::{WebPkiServerVerifier, danger::ServerCertVerifier},
        pki_types::{ServerName, UnixTime},
    };

    #[test]
    fn one_local_ca_verifies_certificates_for_different_lan_addresses() {
        let dir = tempfile::tempdir().unwrap();
        let ca = prepare_ca(&dir.path().join("web")).unwrap();
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from(fs::read(&ca.certificate).unwrap()))
            .unwrap();
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let verifier =
            WebPkiServerVerifier::builder_with_provider(Arc::new(roots), Arc::new(provider))
                .build()
                .unwrap();

        for ip in [Ipv4Addr::new(192, 168, 1, 11), Ipv4Addr::new(10, 0, 0, 4)] {
            let (cert, _) = ca.leaf(ip).unwrap();
            verifier
                .verify_server_cert(&cert, &[], &ServerName::from(ip), &[], UnixTime::now())
                .unwrap();
        }
    }
}
