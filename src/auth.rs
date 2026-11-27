use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use axum::http::{HeaderMap, header};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE_NO_PAD},
};
use josekit::{
    jwe,
    jwk::{Jwk, JwkSet},
    jws::{self, JwsVerifier},
};
use openssl::hash::{MessageDigest, hash};
use serde_json::Value;
use tokio::sync::Mutex;

use crate::config::{Authentication, Bearer};

pub(crate) struct Auth {
    settings: Authentication,
    jwks: Option<Jwks>,
}

struct Jwks {
    url: reqwest::Url,
    http: reqwest::Client,
    keys: Mutex<Option<(Instant, JwkSet)>>,
}

impl Auth {
    pub fn new(settings: Authentication) -> Result<Self> {
        let jwks = settings
            .bearer
            .as_ref()
            .filter(|bearer| settings.enabled && bearer.verify_jwt_signature)
            .map(|bearer| -> Result<Jwks> {
                let url = bearer
                    .jwks_uri
                    .as_deref()
                    .context("Missing JWKS URI")?
                    .parse()?;
                let http = reqwest::Client::builder()
                    .timeout(Duration::from_secs(5))
                    .redirect(reqwest::redirect::Policy::none())
                    .build()?;
                Ok(Jwks {
                    url,
                    http,
                    keys: Mutex::new(None),
                })
            })
            .transpose()?;
        Ok(Self { settings, jwks })
    }

    pub fn challenge(&self) -> String {
        let mut scheme = self.settings.scheme.clone();
        if let Some(realm) = &self.settings.realm {
            let realm = realm.replace('\\', "\\\\").replace('"', "\\\"");
            scheme.push_str(&format!(" realm=\"{realm}\","));
        }
        scheme.push_str(" error=\"invalid_token\"");
        scheme
    }

    pub async fn user(&self, headers: &HeaderMap) -> Result<String> {
        ensure!(self.settings.enabled, "Identity extraction is disabled");
        let auth = headers
            .get(header::AUTHORIZATION)
            .context("Missing Authorization header")?
            .to_str()?;
        let (scheme, credentials) = auth
            .split_once(' ')
            .context("Invalid Authorization header")?;
        let user = match scheme {
            "Basic" => basic_user(credentials)?,
            "Bearer" => {
                let bearer = self
                    .settings
                    .bearer
                    .as_ref()
                    .context("Bearer identity is not configured")?;
                self.bearer_user(bearer, credentials).await?
            }
            _ => bail!("Unsupported authentication scheme"),
        };
        self.transform(&user)
    }

    pub fn transform(&self, user: &str) -> Result<String> {
        let Some(settings) = &self.settings.id_transformation else {
            return Ok(user.to_owned());
        };
        let user = if let Some(hashing) = settings.hash.as_ref().filter(|hashing| hashing.enabled) {
            digest(
                &hashing.algorithm,
                if hashing.hex { "hex" } else { "base64" },
                user.as_bytes(),
            )?
        } else {
            user.to_owned()
        };
        Ok(format!("{}{user}{}", settings.prefix, settings.suffix))
    }

    async fn bearer_user(&self, bearer: &Bearer, token: &str) -> Result<String> {
        let plaintext;
        let token = if token.split('.').count() == 5 {
            let key = bearer
                .decryption_key
                .as_deref()
                .context("Decryption key is required for JWE")?;
            plaintext = decrypt(token, key)?;
            std::str::from_utf8(&plaintext)?
        } else {
            token
        };
        let parts: Vec<_> = token.split('.').collect();
        ensure!(parts.len() == 3, "Invalid JWT");
        let protected: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0])?)?;
        let algorithm = protected["alg"].as_str().context("Missing JWT algorithm")?;
        let payload = if algorithm == "none" {
            ensure!(
                bearer.allow_unsigned && parts[2].is_empty(),
                "Unsigned JWTs are disabled"
            );
            URL_SAFE_NO_PAD.decode(parts[1])?
        } else if let Some(jwks) = &self.jwks {
            let verifier = jwks.verifier(&protected).await?;
            jws::deserialize_compact(token, verifier.as_ref())?.0
        } else {
            URL_SAFE_NO_PAD.decode(parts[1])?
        };
        let claims: Value = serde_json::from_slice(&payload)?;
        if algorithm != "none" && self.jwks.is_some() {
            let now = crate::origin::unix_now();
            if let Some(value) = claims.get("exp") {
                ensure!(
                    value.as_f64().is_some_and(|expiry| expiry > now as f64),
                    "JWT has expired"
                );
            }
            if let Some(value) = claims.get("nbf") {
                ensure!(
                    value.as_f64().is_some_and(|start| start <= now as f64),
                    "JWT is not active"
                );
            }
        }
        let id = claims
            .get(&bearer.claim)
            .context("JWT identity claim is missing")?;
        match id {
            Value::String(id) if !id.is_empty() => Ok(id.clone()),
            Value::Number(_) | Value::Bool(_) => Ok(id.to_string()),
            _ => bail!("JWT identity claim must be a nonempty scalar"),
        }
    }
}

fn basic_user(credentials: &str) -> Result<String> {
    let decoded = STANDARD
        .decode(credentials)
        .or_else(|_| STANDARD_NO_PAD.decode(credentials))?;
    let decoded = String::from_utf8(decoded)?;
    let name = decoded
        .split(':')
        .next()
        .filter(|name| !name.is_empty())
        .context("Invalid Basic credentials")?;
    Ok(name.to_owned())
}

fn decrypt(token: &str, key: &str) -> Result<Vec<u8>> {
    let protected = token.split('.').next().context("Missing JWE header")?;
    let protected: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(protected)?)?;
    let key = URL_SAFE_NO_PAD.decode(key)?;
    let decrypter: Box<dyn jwe::JweDecrypter> = match protected["alg"].as_str() {
        Some("dir") => Box::new(jwe::Dir.decrypter_from_bytes(&key)?),
        Some("A128KW") => Box::new(jwe::A128KW.decrypter_from_bytes(&key)?),
        Some("A192KW") => Box::new(jwe::A192KW.decrypter_from_bytes(&key)?),
        Some("A256KW") => Box::new(jwe::A256KW.decrypter_from_bytes(&key)?),
        Some("A128GCMKW") => Box::new(jwe::A128GCMKW.decrypter_from_bytes(&key)?),
        Some("A192GCMKW") => Box::new(jwe::A192GCMKW.decrypter_from_bytes(&key)?),
        Some("A256GCMKW") => Box::new(jwe::A256GCMKW.decrypter_from_bytes(&key)?),
        _ => bail!("Unsupported JWE algorithm for symmetric keys"),
    };
    Ok(jwe::deserialize_compact(token, decrypter.as_ref())?.0)
}

impl Jwks {
    async fn verifier(&self, header: &Value) -> Result<Box<dyn JwsVerifier>> {
        let alg = header["alg"].as_str().context("Missing JWT algorithm")?;
        ensure!(
            matches!(
                alg,
                "RS256" | "RS384" | "RS512" | "ES256" | "ES384" | "ES512"
            ),
            "Unsupported JWT signature algorithm"
        );
        let kid = header["kid"].as_str();
        let mut keys = self.keys.lock().await;
        if let Some((loaded, set)) = keys.as_ref()
            && loaded.elapsed() < Duration::from_secs(600)
        {
            match select_verifier(set, kid, alg) {
                Ok(verifier) => return Ok(verifier),
                Err(error) if loaded.elapsed() < Duration::from_secs(30) => return Err(error),
                Err(_) => {}
            }
        }
        let bytes = self
            .http
            .get(self.url.clone())
            .send()
            .await?
            .error_for_status()?
            .bytes()
            .await?;
        let set = JwkSet::from_bytes(&bytes)?;
        let verifier = select_verifier(&set, kid, alg);
        *keys = Some((Instant::now(), set));
        verifier
    }
}

fn select_verifier(set: &JwkSet, kid: Option<&str>, alg: &str) -> Result<Box<dyn JwsVerifier>> {
    let mut matches = set.keys().into_iter().filter_map(|key| {
        if kid.is_some_and(|kid| key.key_id() != Some(kid))
            || key.algorithm().is_some_and(|candidate| candidate != alg)
            || key.key_use().is_some_and(|use_| use_ != "sig")
        {
            return None;
        }
        verifier(key, alg).ok()
    });
    let first = matches.next().context("No matching JWKS key")?;
    ensure!(matches.next().is_none(), "Ambiguous JWKS key");
    Ok(first)
}

fn verifier(key: &Jwk, alg: &str) -> Result<Box<dyn JwsVerifier>> {
    Ok(match alg {
        "RS256" => Box::new(jws::RS256.verifier_from_jwk(key)?),
        "RS384" => Box::new(jws::RS384.verifier_from_jwk(key)?),
        "RS512" => Box::new(jws::RS512.verifier_from_jwk(key)?),
        "ES256" => Box::new(jws::ES256.verifier_from_jwk(key)?),
        "ES384" => Box::new(jws::ES384.verifier_from_jwk(key)?),
        "ES512" => Box::new(jws::ES512.verifier_from_jwk(key)?),
        _ => bail!("Unsupported JWT signature algorithm"),
    })
}

pub(crate) fn digest(algorithm: &str, encoding: &str, input: &[u8]) -> Result<String> {
    let digest = MessageDigest::from_name(algorithm).context("Unsupported digest algorithm")?;
    let digest = hash(digest, input)?;
    match encoding {
        "hex" => Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect()),
        "base64" => Ok(STANDARD.encode(digest)),
        _ => bail!("Unsupported digest encoding"),
    }
}
