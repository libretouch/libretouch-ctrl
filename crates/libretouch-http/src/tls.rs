use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::Arc;

use rcgen::{CertificateParams, CertifiedKey, KeyPair, generate_simple_self_signed};
use rustls::ServerConfig;
use rustls::pki_types::pem::{self, PemObject};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use sha2::{Digest, Sha256};
use thiserror::Error;

#[derive(Clone)]
pub struct TlsIdentity {
    pub server_config: Arc<ServerConfig>,
    pub fingerprint: String,
}

impl std::fmt::Debug for TlsIdentity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TlsIdentity")
            .field("server_config", &"[TLS CONFIG]")
            .field("fingerprint", &self.fingerprint)
            .finish()
    }
}

#[derive(Debug, Error)]
pub enum TlsError {
    #[error("TLS identity I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("TLS identity generation failed: {0}")]
    Generate(#[from] rcgen::Error),
    #[error("TLS certificate is invalid: {0}")]
    Certificate(String),
    #[error("TLS identity is incomplete; refusing to regenerate one half")]
    Incomplete,
}

/// Load the identity under `data_dir/identity`, or create it. When there is
/// none yet but `previous` (another state directory) holds one, that one is
/// taken over, so clients that pinned its certificate keep working.
pub fn load_or_generate(
    data_dir: &Path,
    sans: &[String],
    previous: Option<&Path>,
) -> Result<TlsIdentity, TlsError> {
    let identity_dir = data_dir.join("identity");
    fs::create_dir_all(&identity_dir)?;
    fs::set_permissions(&identity_dir, fs::Permissions::from_mode(0o700))?;
    let cert_path = identity_dir.join("cert.pem");
    let key_path = identity_dir.join("key.pem");
    if !cert_path.exists()
        && !key_path.exists()
        && let Some(previous) = previous
    {
        let old = previous.join("identity");
        if let (Ok(cert), Ok(key)) = (
            fs::read(old.join("cert.pem")),
            fs::read(old.join("key.pem")),
        ) {
            write_identity_file(&key_path, &key, 0o600)?;
            write_identity_file(&cert_path, &cert, 0o644)?;
            fs::File::open(&identity_dir)?.sync_all()?;
            tracing::info!(from = %previous.display(), "took over the TLS identity");
        }
    }
    match (cert_path.exists(), key_path.exists()) {
        (false, false) => {
            let CertifiedKey { cert, signing_key } = generate_simple_self_signed(sans.to_vec())?;
            write_identity_file(&key_path, signing_key.serialize_pem().as_bytes(), 0o600)?;
            write_identity_file(&cert_path, cert.pem().as_bytes(), 0o644)?;
            fs::File::open(&identity_dir)?.sync_all()?;
        }
        (false, true) => {
            // Recover the only useful interrupted-generation state without changing the key.
            let key_pem = fs::read_to_string(&key_path)?;
            let signing_key = KeyPair::from_pem(&key_pem)?;
            let cert = CertificateParams::new(sans.to_vec())?.self_signed(&signing_key)?;
            write_identity_file(&cert_path, cert.pem().as_bytes(), 0o644)?;
            fs::File::open(&identity_dir)?.sync_all()?;
        }
        (true, true) => {}
        _ => return Err(TlsError::Incomplete),
    }
    fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600))?;
    let certificate_bytes = fs::read(&cert_path)?;
    let key_bytes = fs::read(&key_path)?;
    let certificates: Vec<CertificateDer<'static>> =
        CertificateDer::pem_slice_iter(&certificate_bytes)
            .collect::<Result<_, _>>()
            .map_err(|error| TlsError::Certificate(error.to_string()))?;
    if certificates.len() != 1 {
        return Err(TlsError::Certificate(
            "identity must contain exactly one certificate".into(),
        ));
    }
    let key = PrivateKeyDer::from_pem_slice(&key_bytes).map_err(|error| match error {
        pem::Error::NoItemsFound => {
            TlsError::Certificate("identity contains no private key".into())
        }
        error => TlsError::Certificate(error.to_string()),
    })?;
    let fingerprint = fingerprint(&certificates[0]);
    // aws-lc-rs is the only provider the crate enables; naming it here keeps
    // the choice independent of the process-wide default provider.
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let server_config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| TlsError::Certificate(error.to_string()))?
        .with_no_client_auth()
        .with_single_cert(certificates, key)
        .map_err(|error| TlsError::Certificate(error.to_string()))?;
    Ok(TlsIdentity {
        server_config: Arc::new(server_config),
        fingerprint,
    })
}

fn write_identity_file(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let temporary = path.with_extension("tmp");
    match fs::remove_file(&temporary) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(temporary, path)
}

fn fingerprint(certificate: &CertificateDer<'_>) -> String {
    use std::fmt::Write as _;

    Sha256::digest(certificate.as_ref()).iter().fold(
        String::with_capacity(64),
        |mut output, byte| {
            write!(output, "{byte:02X}").expect("writing to a String cannot fail");
            output
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_is_stable_and_key_is_private() {
        let directory = std::env::temp_dir().join(format!("libretouch-tls-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        let first = load_or_generate(&directory, &["soundtouch.local".into()], None).unwrap();
        let second = load_or_generate(&directory, &["different.local".into()], None).unwrap();
        assert_eq!(first.fingerprint, second.fingerprint);
        assert_eq!(
            fs::metadata(directory.join("identity/key.pem"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let successor = directory.join("successor");
        let inherited = load_or_generate(&successor, &[], Some(&directory)).unwrap();
        assert_eq!(inherited.fingerprint, first.fingerprint);
        fs::remove_dir_all(directory).unwrap();
    }
}
