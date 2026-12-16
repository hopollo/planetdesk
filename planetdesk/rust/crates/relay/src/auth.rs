//! Offline verification of Firebase ID tokens.
//!
//! Firestore used to be the only thing that told the relay who a peer was.
//! Now the relay verifies the same ID token the host already obtains from
//! Firebase Auth, without any per-request Google call:
//!
//! * RS256 only, against the keys published at [`KEYS_URL`].
//! * `aud` must be the Firebase project, `iss` must be that project's
//!   securetoken issuer, `exp` is checked by the JWT library, `sub` is the uid.
//! * The keys are cached for the `Cache-Control: max-age` Google sends, so a
//!   busy relay fetches them about once an hour.
//!
//! No Firestore traffic is generated, and no token is ever stored.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::Engine;
use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use serde::Deserialize;

pub const KEYS_URL: &str =
    "https://www.googleapis.com/robot/v1/metadata/x509/securetoken@system.gserviceaccount.com";

/// How long Google's keys are trusted when the response carries no max-age.
const DEFAULT_KEY_TTL: Duration = Duration::from_secs(3600);

#[derive(Deserialize)]
struct Claims {
    sub: String,
}

/// RS256 public keys by `kid`, stored as base64url big-endian modulus and
/// exponent. A parsed `DecodingKey` is rebuilt per check, which is cheap.
#[derive(Clone, Debug, Default)]
pub struct KeySet {
    pub keys: HashMap<String, (String, String)>,
}

impl KeySet {
    /// Parses the JSON map of `kid -> X.509 certificate PEM` Google serves.
    pub fn from_x509_json(body: &str) -> Result<Self, String> {
        let certs: HashMap<String, String> = serde_json::from_str(body)
            .map_err(|e| format!("signing keys are not a JSON map: {e}"))?;
        if certs.is_empty() {
            return Err("Google returned no signing keys".into());
        }
        let mut keys = HashMap::with_capacity(certs.len());
        for (kid, pem) in certs {
            let (modulus, exponent) =
                rsa_components_from_cert(&pem).map_err(|e| format!("signing key {kid}: {e}"))?;
            keys.insert(kid, (b64url(&modulus), b64url(&exponent)));
        }
        Ok(Self { keys })
    }

    #[cfg(test)]
    pub fn insert_b64(&mut self, kid: impl Into<String>, modulus: &str, exponent: &str) {
        self.keys
            .insert(kid.into(), (modulus.into(), exponent.into()));
    }
}

fn b64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn rsa_components_from_cert(pem_text: &str) -> Result<(Vec<u8>, Vec<u8>), String> {
    let (_, pem) = x509_parser::pem::parse_x509_pem(pem_text.as_bytes())
        .map_err(|e| format!("bad PEM: {e}"))?;
    let cert = pem
        .parse_x509()
        .map_err(|e| format!("bad certificate: {e}"))?;
    match cert
        .tbs_certificate
        .subject_pki
        .parsed()
        .map_err(|e| format!("bad subject key: {e}"))?
    {
        x509_parser::public_key::PublicKey::RSA(rsa) => {
            // DER pads a high-bit integer with 0x00; the verifier wants it minimal.
            let trim = |b: &[u8]| {
                let start = b.iter().position(|&x| x != 0).unwrap_or(b.len());
                b[start..].to_vec()
            };
            Ok((trim(rsa.modulus), trim(rsa.exponent)))
        }
        other => Err(format!("unexpected key type {other:?}")),
    }
}

/// Checks the token's signature and Firebase claims against `keys`.
pub fn verify_with_keys(token: &str, project: &str, keys: &KeySet) -> Result<String, String> {
    let header = decode_header(token).map_err(|e| format!("bad token header: {e}"))?;
    if header.alg != Algorithm::RS256 {
        return Err("token is not RS256".into());
    }
    let kid = header.kid.ok_or("token has no key id")?;
    let (modulus, exponent) = keys
        .keys
        .get(&kid)
        .ok_or_else(|| "token key id is unknown".to_string())?;
    let key = DecodingKey::from_rsa_components(modulus, exponent)
        .map_err(|e| format!("signing key is unusable: {e}"))?;

    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_audience(&[project]);
    validation.set_issuer(&[format!("https://securetoken.google.com/{project}")]);
    validation.leeway = 30;
    let data =
        decode::<Claims>(token, &key, &validation).map_err(|e| format!("token rejected: {e}"))?;
    let uid = data.claims.sub.trim().to_string();
    if uid.is_empty() {
        return Err("token has no subject".into());
    }
    Ok(uid)
}

/// Verifies tokens for one Firebase project, caching Google's keys.
pub struct Verifier {
    project: String,
    url: &'static str,
    cache: Mutex<Option<(KeySet, Instant)>>,
    last_fetch: Mutex<Option<Instant>>,
}

impl Verifier {
    pub fn new(project: impl Into<String>) -> Self {
        Self {
            project: project.into(),
            url: KEYS_URL,
            cache: Mutex::new(None),
            last_fetch: Mutex::new(None),
        }
    }

    /// Blocking: may fetch Google's keys once per cache lifetime. The relay
    /// calls this on the blocking pool.
    pub fn verify(&self, token: &str) -> Result<String, String> {
        let header = decode_header(token).map_err(|e| format!("bad token header: {e}"))?;
        if header.alg != Algorithm::RS256 {
            return Err("token is not RS256".into());
        }
        let kid = header.kid.ok_or("token has no key id")?.to_string();

        if let Some(keys) = self.cached_for(&kid) {
            return verify_with_keys(token, &self.project, &keys);
        }
        // An unknown key id must not let anyone make the relay hammer Google:
        // refetch at most once a minute, otherwise judge with what we have.
        if let Ok(mut last) = self.last_fetch.lock() {
            if last.is_some_and(|t| t.elapsed() < Duration::from_secs(60)) {
                let keys = self
                    .cache
                    .lock()
                    .ok()
                    .and_then(|c| c.as_ref().map(|(k, _)| k.clone()));
                return match keys {
                    Some(keys) => verify_with_keys(token, &self.project, &keys),
                    None => Err("signing keys unavailable, retry later".into()),
                };
            }
            *last = Some(Instant::now());
        }

        let (keys, ttl) = fetch_keys(self.url)?;
        let result = verify_with_keys(token, &self.project, &keys);
        if let Ok(mut cache) = self.cache.lock() {
            *cache = Some((keys, Instant::now() + ttl));
        }
        result
    }

    fn cached_for(&self, kid: &str) -> Option<KeySet> {
        let cache = self.cache.lock().ok()?;
        let (keys, expires) = cache.as_ref()?;
        (Instant::now() < *expires && keys.keys.contains_key(kid)).then(|| keys.clone())
    }
}

fn fetch_keys(url: &str) -> Result<(KeySet, Duration), String> {
    let response = ureq::get(url)
        .timeout(Duration::from_secs(10))
        .call()
        .map_err(|e| format!("fetch signing keys: {e}"))?;
    let max_age = response
        .header("Cache-Control")
        .and_then(parse_max_age)
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_KEY_TTL);
    let body = response
        .into_string()
        .map_err(|e| format!("read signing keys: {e}"))?;
    Ok((
        KeySet::from_x509_json(&body)?,
        max_age.max(Duration::from_secs(60)),
    ))
}

/// `public, max-age=20401, must-revalidate` -> 20401.
fn parse_max_age(header: &str) -> Option<u64> {
    header.split(',').find_map(|part| {
        part.trim()
            .strip_prefix("max-age=")
            .map(|value| value.trim().trim_matches('"'))
            .and_then(|value| value.parse().ok())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use jsonwebtoken::{encode, EncodingKey, Header};
    use serde_json::json;

    const PROJECT: &str = "planetdesk-test";
    const KID: &str = "test-key";

    /// A throwaway 2048-bit RSA key generated only for these tests. It signs
    /// nothing outside this module and grants no access to anything; keeping it
    /// here means the suite never spends seconds generating a key.
    const TEST_KEY_PEM: &str = "\
-----BEGIN PRIVATE KEY-----
MIIEvgIBADANBgkqhkiG9w0BAQEFAASCBKgwggSkAgEAAoIBAQDQSfGZtS3kglWf
VQwnEykqfeOzOtZaimbrJtx6A9o/y4lbIEgTjipATY8FOenWmVjfJ3upYwt/aM47
4op1WqbQ2SQ3D9QdasTVP1DBVGC853rTKXJjtoaq73tcfuCnDXfQGdFPjiUtaPTL
6HwNyl069nq6K8AqU+BsTqfOC/8zHvsJwusSNxV1PYQOajv0mRn4VQb+tnerk+wp
v4u+3z43GctPN/NdpjQj0xfDYKfCQrvxrSjgZAHxcRnVtF0p3zgMZLyUdp2J6L7M
tBsQNN7vk6NiTJz1FMvFYzDG4UtRy1GXWgct55IMbUu6RmbyAqJb1oUYScYIEGGJ
eLWAZufhAgMBAAECggEBAJLr1bPqjRimpubhAtV9OohyjG8cjZ8ICVjN7K9UkFp3
o8fXmX/RxBPfoYa6Nyvct0eRfjUZXD7fGro7LhdhflHLGTSNwb2OVpFlO/1jG2mk
jorsrXeQhKWGj6nLBYRQh7cOvwoy5h6F7kb3EqpXmDPDMQapXb99sswzH0LES5su
dTjRm0wzKWxuNiM+GsvP46gtZCHpYJg7buix3VtjIaXAtmZ80w0l+BbTNKJ7BWpk
UrWl+yBp2sorE9PDao263e2ye8MiDnw2LHRZk0DDt8zuBwppyN91xh9xGPnurg9Y
54RfaOHueiKglgz7EXPE+bbSm/zC57kKMF1f0FFHQcECgYEA3giM/iT8xJYA1SWj
DrSShSkosSxKhxzkbFi6DiYs23DnuRpzqhIMbfV9UOj61kynar6vSZ5kNUf+3pzf
C0+STU/LotRgUsQFX2Wfl5ZDeRDxtks8hegzhUqbFDiZmsXqPd1mmRXI9vszuoRZ
naJ0uBlL72rtPxGFSz8cXq0h5GUCgYEA8CceHMj/Rjg4TiU0b82waqIcseK9Flw/
VLtgJMODHBXQzg07OqR8v9dlX8ZaWDJTAo1MPQKTQ3rrKkho4JwuVASFM2ob0iXX
zl2Wlj9b61k02rlypOYfgtWmVC644bXn0TjFkgQN4ZzC93OLBSteQoh4cxSodVpv
H+gNoIQPR80CgYEAgtnpNdHYgYahoPwYV49FlmKGT7v5hB0b5Vp48+O9pempNqaH
KeCPILJ/kxJq2aa9N6R/K1TEW749TzaGIGVZpGR1b1XYGo7ZV7pNTonI4+1/dd5r
IcORsWkhcc5VgChJfwIe9/Mlx6CNgMuFAOh//wsxfDy46uVJd+oOryE7ix0CgYAU
2bCZmzHerN7mmgBVfKxGddC7+Q2ltViiSKpuRrNJavN4EFoGG2XhWhgpGpWZdrUS
UaY+3cxfXXqxbxv79FNpZAMUla/YrQRxnFqIrPOUGWinXNaBTqGJwHbydCQFJL/9
wEoXBVcXMX8T8OovBrbmW+bpRu/hUHq5cHJOb2jMOQKBgDjcChd3ESMWhTe2GrWX
gbuIVpK63fx4goT1tcJI244lbPgxWAIUOLpLqNit74ZnAcE9h9f8jG6HhDqf/cy3
ItqN9R4La7OlmfyeEv9VgnoMsNshsaGQe1AshbEx7iLP9WdVhv5Ko6nSGPF32gAO
K7CzHkoQhhA92E18ORc4kARS
-----END PRIVATE KEY-----
";

    const TEST_MODULUS: &str = "0EnxmbUt5IJVn1UMJxMpKn3jszrWWopm6ybcegPaP8uJWyBIE44qQE2PBTnp1plY3yd7qWMLf2jOO-KKdVqm0NkkNw_UHWrE1T9QwVRgvOd60ylyY7aGqu97XH7gpw130BnRT44lLWj0y-h8DcpdOvZ6uivAKlPgbE6nzgv_Mx77CcLrEjcVdT2EDmo79JkZ-FUG_rZ3q5PsKb-Lvt8-NxnLTzfzXaY0I9MXw2CnwkK78a0o4GQB8XEZ1bRdKd84DGS8lHadiei-zLQbEDTe75OjYkyc9RTLxWMwxuFLUctRl1oHLeeSDG1LukZm8gKiW9aFGEnGCBBhiXi1gGbn4Q";
    const TEST_EXPONENT: &str = "AQAB";

    fn test_key() -> KeySet {
        let mut keys = KeySet::default();
        keys.insert_b64(KID, TEST_MODULUS, TEST_EXPONENT);
        keys
    }

    fn token(claims: serde_json::Value) -> String {
        token_with_kid(KID, claims)
    }

    fn token_with_kid(kid: &str, claims: serde_json::Value) -> String {
        let encoding = EncodingKey::from_rsa_pem(TEST_KEY_PEM.as_bytes()).expect("encoding key");
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(kid.to_string());
        encode(&header, &claims, &encoding).expect("sign")
    }

    fn valid_claims() -> serde_json::Value {
        let exp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 3600;
        json!({
            "sub": "uid-1",
            "aud": PROJECT,
            "iss": format!("https://securetoken.google.com/{PROJECT}"),
            "exp": exp,
        })
    }

    #[test]
    fn accepts_a_valid_token_and_returns_the_uid() {
        let keys = test_key();
        let token = token(valid_claims());
        assert_eq!(verify_with_keys(&token, PROJECT, &keys).unwrap(), "uid-1");
    }

    #[test]
    fn rejects_the_wrong_audience_or_issuer() {
        let keys = test_key();
        let mut claims = valid_claims();
        claims["aud"] = json!("another-project");
        let wrong_aud = token(claims);
        assert!(verify_with_keys(&wrong_aud, PROJECT, &keys).is_err());

        let mut claims = valid_claims();
        claims["iss"] = json!("https://securetoken.google.com/another-project");
        let wrong_iss = token(claims);
        assert!(verify_with_keys(&wrong_iss, PROJECT, &keys).is_err());
    }

    #[test]
    fn rejects_an_expired_token_or_an_unknown_key_id() {
        let keys = test_key();
        let mut claims = valid_claims();
        claims["exp"] = json!(1_500_000_000u64);
        let expired = token(claims);
        assert!(verify_with_keys(&expired, PROJECT, &keys).is_err());

        // A key id the set has never seen, and a token checked against an
        // empty set, are both refused instead of trusted by default.
        let unknown_kid = token_with_kid("unknown-key", valid_claims());
        assert!(verify_with_keys(&unknown_kid, PROJECT, &keys).is_err());
        assert!(verify_with_keys(&token(valid_claims()), PROJECT, &KeySet::default()).is_err());
    }

    #[test]
    fn rejects_an_empty_subject() {
        let keys = test_key();
        let mut claims = valid_claims();
        claims["sub"] = json!("");
        let token = token(claims);
        assert!(verify_with_keys(&token, PROJECT, &keys).is_err());
    }

    #[test]
    fn parses_the_cache_control_header() {
        assert_eq!(
            parse_max_age("public, max-age=20401, must-revalidate"),
            Some(20401)
        );
        assert_eq!(parse_max_age("no-cache"), None);
    }
}
