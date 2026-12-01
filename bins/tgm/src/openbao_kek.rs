use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use reqwest::header::HeaderValue;
use reqwest::{Certificate, Client, Url, redirect::Policy};
use serde::{Deserialize, Serialize};
use tgm_core::kek::{DEK_LEN, Kek, KekContext, KekError};
use tgm_core::secret::Secret;
use zeroize::{Zeroize, Zeroizing};

#[derive(Debug)]
pub struct OpenBaoKek {
    client: Client,
    addr: Url,
    token: Secret<String>,
    key: String,
    key_version: u32,
    kek_id: String,
}

#[derive(Serialize)]
struct EncryptRequest<'a> {
    plaintext: &'a str,
    context: &'a str,
    key_version: u32,
}

#[derive(Deserialize)]
struct EncryptResponse {
    data: EncryptData,
}

#[derive(Deserialize)]
struct EncryptData {
    ciphertext: String,
}

#[derive(Serialize)]
struct DecryptRequest<'a> {
    ciphertext: &'a str,
    context: &'a str,
}

#[derive(Deserialize)]
struct DecryptResponse {
    data: DecryptData,
}

#[derive(Deserialize)]
struct DecryptData {
    plaintext: String,
}

impl Drop for DecryptData {
    fn drop(&mut self) {
        self.plaintext.zeroize();
    }
}

impl OpenBaoKek {
    pub fn new(
        addr: &str,
        token: String,
        key: &str,
        key_version: u32,
        cacert: Option<&str>,
    ) -> Result<Self, KekError> {
        let token = Secret::new(token);
        let addr = Url::parse(addr).map_err(|_| KekError::Crypto)?;
        let loopback = match addr.host() {
            Some(url::Host::Ipv4(address)) => address.is_loopback(),
            Some(url::Host::Ipv6(address)) => address.is_loopback(),
            Some(url::Host::Domain(_)) | None => false,
        };
        if addr.scheme() != "https"
            || !loopback
            || !addr.username().is_empty()
            || addr.password().is_some()
            || addr.path() != "/"
            || addr.query().is_some()
            || addr.fragment().is_some()
            || token.expose().is_empty()
            || !valid_key(key)
            || key_version == 0
        {
            return Err(KekError::Crypto);
        }
        let mut builder = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .connect_timeout(std::time::Duration::from_secs(3))
            .timeout(std::time::Duration::from_secs(10));
        if let Some(path) = cacert.filter(|path| !path.is_empty()) {
            let certificate = Self::load_ca_cert(path)?;
            builder = builder.add_root_certificate(certificate);
        }
        let client = builder.build().map_err(|_| KekError::Crypto)?;
        Ok(Self {
            client,
            addr,
            token,
            key: key.to_owned(),
            key_version,
            kek_id: format!("openbao:{key}:v{key_version}"),
        })
    }

    pub fn validate_ca_cert(path: &str) -> Result<(), KekError> {
        Self::load_ca_cert(path).map(|_| ())
    }

    fn load_ca_cert(path: &str) -> Result<Certificate, KekError> {
        use std::io::Read;
        use std::os::unix::fs::MetadataExt;

        let ca_path = std::path::Path::new(path);
        if !ca_path.is_absolute() {
            return Err(KekError::Crypto);
        }
        let uid = std::fs::metadata("/proc/self")
            .map_err(|_| KekError::Crypto)?
            .uid();
        for parent in ca_path.ancestors().skip(1) {
            let metadata = std::fs::symlink_metadata(parent).map_err(|_| KekError::Crypto)?;
            if !metadata.is_dir()
                || metadata.file_type().is_symlink()
                || (metadata.uid() != 0 && metadata.uid() != uid)
                || metadata.mode() & 0o022 != 0
            {
                return Err(KekError::Crypto);
            }
        }
        let metadata = std::fs::symlink_metadata(ca_path).map_err(|_| KekError::Crypto)?;
        if !metadata.is_file()
            || metadata.file_type().is_symlink()
            || metadata.len() > 1_048_576
            || (metadata.uid() != 0 && metadata.uid() != uid)
            || metadata.mode() & 0o022 != 0
        {
            return Err(KekError::Crypto);
        }
        let file = std::fs::File::open(ca_path).map_err(|_| KekError::Crypto)?;
        let opened = file.metadata().map_err(|_| KekError::Crypto)?;
        if !opened.is_file() || opened.dev() != metadata.dev() || opened.ino() != metadata.ino() {
            return Err(KekError::Crypto);
        }
        let mut pem = Vec::with_capacity(opened.len() as usize);
        file.take(1_048_577)
            .read_to_end(&mut pem)
            .map_err(|_| KekError::Crypto)?;
        if pem.len() > 1_048_576 {
            pem.zeroize();
            return Err(KekError::Crypto);
        }
        let certificate = Certificate::from_pem(&pem).map_err(|_| KekError::Crypto);
        pem.zeroize();
        certificate
    }

    #[cfg(test)]
    fn with_client(client: Client, addr: Url, token: &str, key: &str) -> Self {
        Self {
            client,
            addr,
            token: Secret::new(token.to_owned()),
            key: key.to_owned(),
            key_version: 1,
            kek_id: format!("openbao:{key}:v1"),
        }
    }

    fn token_header(&self) -> Result<HeaderValue, KekError> {
        let mut header =
            HeaderValue::from_str(self.token.expose()).map_err(|_| KekError::Crypto)?;
        header.set_sensitive(true);
        Ok(header)
    }

    fn endpoint(&self, operation: &str) -> Result<Url, KekError> {
        self.addr
            .join(&format!("v1/transit/{operation}/{}", self.key))
            .map_err(|_| KekError::Crypto)
    }

    fn context(context: &KekContext) -> Result<String, KekError> {
        let context = context
            .pairs()
            .into_iter()
            .collect::<std::collections::BTreeMap<_, _>>();
        serde_json::to_vec(&context)
            .map(|bytes| BASE64.encode(bytes))
            .map_err(|_| KekError::Crypto)
    }
}

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

#[async_trait::async_trait]
impl Kek for OpenBaoKek {
    async fn wrap(
        &self,
        dek: &Secret<[u8; DEK_LEN]>,
        context: &KekContext,
    ) -> Result<Vec<u8>, KekError> {
        let plaintext = Zeroizing::new(BASE64.encode(dek.expose()));
        let context = Self::context(context)?;
        let response = self
            .client
            .post(self.endpoint("encrypt")?)
            .header("X-Vault-Token", self.token_header()?)
            .json(&EncryptRequest {
                plaintext: &plaintext,
                context: &context,
                key_version: self.key_version,
            })
            .send()
            .await
            .map_err(|_| KekError::Crypto)?;
        if !response.status().is_success() {
            return Err(KekError::Crypto);
        }
        let body: EncryptResponse = response.json().await.map_err(|_| KekError::Crypto)?;
        if ciphertext_version(&body.data.ciphertext) != Some(self.key_version) {
            return Err(KekError::Crypto);
        }
        Ok(body.data.ciphertext.into_bytes())
    }

    async fn unwrap(
        &self,
        ciphertext: &[u8],
        context: &KekContext,
    ) -> Result<Secret<[u8; DEK_LEN]>, KekError> {
        let ciphertext = std::str::from_utf8(ciphertext).map_err(|_| KekError::Crypto)?;
        if !ciphertext.starts_with("vault:v") {
            return Err(KekError::Crypto);
        }
        let version = ciphertext_version(ciphertext).ok_or(KekError::Crypto)?;
        if version != self.key_version {
            return Err(KekError::Crypto);
        }
        let context = Self::context(context)?;
        let response = self
            .client
            .post(self.endpoint("decrypt")?)
            .header("X-Vault-Token", self.token_header()?)
            .json(&DecryptRequest {
                ciphertext,
                context: &context,
            })
            .send()
            .await
            .map_err(|_| KekError::Crypto)?;
        if !response.status().is_success() {
            return Err(KekError::Crypto);
        }
        let mut body: DecryptResponse = response.json().await.map_err(|_| KekError::Crypto)?;
        let encoded_plaintext = Zeroizing::new(std::mem::take(&mut body.data.plaintext));
        let mut plaintext = BASE64
            .decode(encoded_plaintext.as_bytes())
            .map_err(|_| KekError::Crypto)?;
        if plaintext.len() != DEK_LEN {
            plaintext.zeroize();
            return Err(KekError::Crypto);
        }
        let mut dek = [0; DEK_LEN];
        dek.copy_from_slice(&plaintext);
        plaintext.zeroize();
        Ok(Secret::new(dek))
    }

    fn kek_id(&self) -> &str {
        &self.kek_id
    }
}

fn ciphertext_version(ciphertext: &str) -> Option<u32> {
    ciphertext
        .strip_prefix("vault:v")
        .and_then(|suffix| suffix.split_once(':'))
        .and_then(|(version, _)| version.parse::<u32>().ok())
        .filter(|version| *version > 0)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic)] // 测试模块沿用仓库既有约定（见 kms_kek.rs、crates/db/tests/*）
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    fn response(status: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn mock_server(responses: Vec<(String, String)>) -> (Url, thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
        let address = listener.local_addr().expect("mock address");
        let handle = thread::spawn(move || {
            let mut requests = Vec::new();
            for (status, body) in responses {
                let (mut stream, _) = listener.accept().expect("accept");
                let mut bytes = Vec::new();
                let mut buffer = [0; 4096];
                loop {
                    let count = stream.read(&mut buffer).expect("read request");
                    if count == 0 {
                        break;
                    }
                    bytes.extend_from_slice(&buffer[..count]);
                    if bytes.windows(4).any(|window| window == b"\r\n\r\n") {
                        let request = String::from_utf8_lossy(&bytes);
                        let header_end = request.find("\r\n\r\n").expect("headers") + 4;
                        let content_length = request[..header_end]
                            .lines()
                            .find_map(|line| {
                                line.to_ascii_lowercase()
                                    .strip_prefix("content-length: ")
                                    .and_then(|value| value.parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if bytes.len() >= header_end + content_length {
                            break;
                        }
                    }
                }
                requests.push(String::from_utf8_lossy(&bytes).into_owned());
                stream
                    .write_all(response(&status, &body).as_bytes())
                    .expect("write response");
            }
            requests
        });
        (
            Url::parse(&format!("http://{address}/")).expect("mock URL"),
            handle,
        )
    }

    fn mock_client() -> Client {
        Client::builder().build().expect("mock client")
    }

    #[tokio::test]
    async fn transit_roundtrip_sends_context_and_decrypts_dek() {
        let dek = [0x5a; DEK_LEN];
        let encoded = BASE64.encode(dek);
        let responses = vec![
            (
                "200 OK".to_owned(),
                "{\"data\":{\"ciphertext\":\"vault:v1:dGVzdA==\"}}".to_owned(),
            ),
            (
                "200 OK".to_owned(),
                format!("{{\"data\":{{\"plaintext\":\"{encoded}\"}}}}"),
            ),
        ];
        let (addr, server) = mock_server(responses);
        let kek = OpenBaoKek::with_client(mock_client(), addr, "secret-token", "tgm-kek");
        let context = KekContext::new(7, 42);
        let wrapped = kek.wrap(&Secret::new(dek), &context).await.expect("wrap");
        let unwrapped = kek.unwrap(&wrapped, &context).await.expect("unwrap");
        assert_eq!(unwrapped.expose(), &dek);
        assert_eq!(kek.kek_id(), "openbao:tgm-kek:v1");
        let requests = server.join().expect("server thread");
        assert_eq!(requests.len(), 2);
        assert!(requests.iter().all(|request| {
            request
                .to_ascii_lowercase()
                .contains("x-vault-token: secret-token")
        }));
        assert!(
            requests
                .iter()
                .all(|request| request.contains("\"context\":"))
        );
        assert!(requests.iter().all(|request| !request.contains("5a5a5a")));
    }

    #[tokio::test]
    async fn changed_context_is_rejected_by_transit() {
        let dek = [0x5a; DEK_LEN];
        let responses = vec![
            (
                "200 OK".to_owned(),
                "{\"data\":{\"ciphertext\":\"vault:v1:dGVzdA==\"}}".to_owned(),
            ),
            (
                "403 Forbidden".to_owned(),
                "{\"errors\":[\"invalid ciphertext\"]}".to_owned(),
            ),
        ];
        let (addr, server) = mock_server(responses);
        let kek = OpenBaoKek::with_client(mock_client(), addr, "secret-token", "tgm-kek");
        let wrapped = kek
            .wrap(&Secret::new(dek), &KekContext::new(7, 42))
            .await
            .expect("wrap");
        assert!(kek.unwrap(&wrapped, &KekContext::new(8, 42)).await.is_err());
        let requests = server.join().expect("server thread");
        assert!(
            requests[0].contains(
                &BASE64.encode(
                    serde_json::to_vec(
                        &KekContext::new(7, 42)
                            .pairs()
                            .into_iter()
                            .collect::<std::collections::BTreeMap<_, _>>()
                    )
                    .expect("ctx")
                )
            )
        );
        assert!(
            requests[1].contains(
                &BASE64.encode(
                    serde_json::to_vec(
                        &KekContext::new(8, 42)
                            .pairs()
                            .into_iter()
                            .collect::<std::collections::BTreeMap<_, _>>()
                    )
                    .expect("ctx")
                )
            )
        );
    }

    #[tokio::test]
    async fn server_error_is_generic_and_does_not_echo_body_or_token() {
        let responses = vec![(
            "403 Forbidden".to_owned(),
            "{\"errors\":[\"secret-token plaintext-marker\"]}".to_owned(),
        )];
        let (addr, server) = mock_server(responses);
        let kek = OpenBaoKek::with_client(mock_client(), addr, "secret-token", "tgm-kek");
        let error = kek
            .unwrap(b"vault:v1:dGVzdA==", &KekContext::new(7, 42))
            .await
            .expect_err("403 must fail closed");
        assert_eq!(error.to_string(), "KEK 操作失败");
        assert!(!format!("{error:?}").contains("secret-token"));
        assert!(!format!("{error:?}").contains("plaintext-marker"));
        assert_eq!(server.join().expect("server thread").len(), 1);
    }

    #[tokio::test]
    #[ignore = "requires a running isolated OpenBao Transit service"]
    async fn live_openbao_transit_acceptance() {
        let addr = std::env::var("TGM_OPENBAO_ADDR").expect("OpenBao endpoint");
        let token = std::env::var("TGM_OPENBAO_TOKEN").expect("role-scoped OpenBao token");
        let key = std::env::var("TGM_OPENBAO_KEY").expect("Transit key");
        let key_version = std::env::var("TGM_OPENBAO_KEY_VERSION")
            .expect("Transit key version")
            .parse::<u32>()
            .expect("positive Transit key version");
        let cacert = std::env::var("TGM_OPENBAO_CACERT").expect("Transit CA file");
        let role = std::env::var("TGM_OPENBAO_TEST_ROLE").expect("role permission profile");
        let kek = OpenBaoKek::new(&addr, token, &key, key_version, Some(&cacert))
            .expect("OpenBao client configuration");
        if role == "control-plane" {
            tgm_core::kek::encrypt_only_self_test(&kek)
                .await
                .expect("control-plane encrypt-only Transit policy");
            return;
        }
        assert!(matches!(
            role.as_str(),
            "bot-gateway" | "mtproto-worker" | "delivery"
        ));
        tgm_core::kek::self_test(&kek)
            .await
            .expect("Transit encrypt/decrypt roundtrip");
        let ciphertext = kek
            .wrap(&Secret::new([0x39; DEK_LEN]), &KekContext::new(71, 93))
            .await
            .expect("wrap for context check");
        assert!(
            kek.unwrap(&ciphertext, &KekContext::new(72, 93))
                .await
                .is_err()
        );
    }

    #[test]
    fn production_client_requires_https_and_valid_key_name() {
        assert!(
            OpenBaoKek::new("http://127.0.0.1:8200", "token".to_owned(), "key", 1, None).is_err()
        );
        assert!(
            OpenBaoKek::new(
                "https://127.0.0.1:8200",
                "token".to_owned(),
                "../key",
                1,
                None
            )
            .is_err()
        );
        assert!(
            OpenBaoKek::new(
                "https://openbao.internal:8200",
                "token".to_owned(),
                "key",
                1,
                None,
            )
            .is_err()
        );
        assert_eq!(
            format!("{:?}", Secret::new("secret-token".to_owned())),
            "[REDACTED]"
        );
    }
}
