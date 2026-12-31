//! Admin JWTs, passwords and subscription tokens, byte compatible with Marzban.
use base64::{engine::general_purpose as b64, Engine};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const SUB_B64: base64::engine::GeneralPurpose = base64::engine::GeneralPurpose::new(
    &base64::alphabet::URL_SAFE,
    base64::engine::GeneralPurposeConfig::new()
        .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent),
);

fn signature(data: &str, secret: &str) -> String {
    let d = Sha256::digest(format!("{data}{secret}").as_bytes());
    b64::URL_SAFE.encode(d)[..10].to_string()
}

pub fn create_sub_token(username: &str, secret: &str, now: i64) -> String {
    let data = b64::URL_SAFE_NO_PAD.encode(format!("{username},{now}"));
    let sig = signature(&data, secret);
    data + &sig
}

fn mac(secret: &str, msg: &str) -> Vec<u8> {
    let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("any key length");
    m.update(msg.as_bytes());
    m.finalize().into_bytes().to_vec()
}

pub fn jwt_encode(claims: &Value, secret: &str) -> String {
    let head = b64::URL_SAFE_NO_PAD.encode(r#"{"alg":"HS256","typ":"JWT"}"#);
    let body = b64::URL_SAFE_NO_PAD.encode(claims.to_string());
    let msg = format!("{head}.{body}");
    let sig = b64::URL_SAFE_NO_PAD.encode(mac(secret, &msg));
    format!("{msg}.{sig}")
}

/// Verify signature (HS256 only) and expiry.
pub fn jwt_decode(token: &str, secret: &str, now: i64) -> Option<Value> {
    let mut it = token.split('.');
    let (h, p, s) = (it.next()?, it.next()?, it.next()?);
    if it.next().is_some() {
        return None;
    }
    let header: Value = serde_json::from_slice(&b64::URL_SAFE_NO_PAD.decode(h).ok()?).ok()?;
    if header["alg"] != "HS256" {
        return None;
    }
    let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).ok()?;
    m.update(format!("{h}.{p}").as_bytes());
    m.verify_slice(&b64::URL_SAFE_NO_PAD.decode(s).ok()?).ok()?;
    let claims: Value = serde_json::from_slice(&b64::URL_SAFE_NO_PAD.decode(p).ok()?).ok()?;
    if claims.get("exp").and_then(|e| e.as_f64()).map_or(false, |e| e < now as f64) {
        return None;
    }
    Some(claims)
}

// Independent of the subscription key. Admin sessions deliberately expire on restart.
static ADMIN_KEY: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    b64::URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>())
});

pub fn session_generation(username: &str, account_id: Option<i64>, credential: &str) -> String {
    let generation_data = json!(["marzlite-admin-session", account_id, username, credential]);
    b64::URL_SAFE_NO_PAD.encode(mac(&ADMIN_KEY, &generation_data.to_string()))
}

pub fn admin_token(username: &str, sudo: bool, generation: String, now: i64, minutes: i64) -> String {
    let mut c = json!({"sub": username, "access": if sudo {"sudo"} else {"admin"}, "iat": now, "generation": generation});
    c["exp"] = json!(now + minutes.clamp(1, 1440) * 60);
    jwt_encode(&c, &ADMIN_KEY)
}

pub fn admin_claims(token: &str, now: i64) -> Option<Value> {
    let c = jwt_decode(token, &ADMIN_KEY, now)?;
    let expires = c["exp"].as_i64()?;
    let issued = c["iat"].as_i64()?;
    (issued <= now && now < expires).then_some(c)
}

pub fn bound_sub_token(username: &str, id: i64, generation: i64, created: i64, key: &str, now: i64) -> String {
    // Retain Marzban's JWT subscription shape so rollback accepts new links.
    jwt_encode(&json!({"sub": username, "access": "subscription", "iat": now.max(generation).max(created),
        "ml_user_id": id, "ml_generation": generation}), key)
}

pub fn sub_identity(token: &str, key: &str, now: i64) -> Option<(String, i64, Option<(i64, i64)>)> {
    if token.len() > 4096 { return None; }
    if token.starts_with("eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.") {
        let c = jwt_decode(token, key, now)?;
        if c["access"] != "subscription" { return None; }
        if c.get("ml_user_id").is_some() || c.get("ml_generation").is_some() {
            return Some((c["sub"].as_str()?.to_owned(), c["iat"].as_i64()?,
                Some((c["ml_user_id"].as_i64()?, c["ml_generation"].as_i64()?))));
        }
    }
    let (name, at) = parse_sub_token(token, key, now)?;
    Some((name, at, None))
}

/// Returns (username, created_at) for a valid subscription token.
pub fn parse_sub_token(token: &str, secret: &str, now: i64) -> Option<(String, i64)> {
    if token.len() < 15 || !token.is_ascii() {
        return None;
    }
    if token.starts_with("eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.") {
        let c = jwt_decode(token, secret, now)?;
        if c["access"] != "subscription" {
            return None;
        }
        return Some((c["sub"].as_str()?.to_string(), c["iat"].as_f64()? as i64));
    }
    let (data, sig) = token.split_at(token.len() - 10);
    let decoded = String::from_utf8(SUB_B64.decode(data).ok()?).ok()?;
    let expect = signature(data, secret);
    // constant-time comparison
    if expect.bytes().zip(sig.bytes()).fold(0u8, |a, (x, y)| a | (x ^ y)) != 0 {
        return None;
    }
    let mut parts = decoded.split(',');
    let user = parts.next()?.to_string();
    let at = parts.next()?.parse().ok()?;
    Some((user, at))
}

#[cfg(test)]
mod tests {
    use super::*;
    // Vectors produced by the Python implementation in Marzban's app/utils/jwt.py.
    #[test]
    fn sub_token_matches_python() {
        let t = create_sub_token("ali_test", "secretkey", 1700000000);
        assert_eq!(t, include_str!("testdata_token.txt").trim());
        assert_eq!(parse_sub_token(&t, "secretkey", 0), Some(("ali_test".into(), 1700000000)));
        assert_eq!(parse_sub_token(&t, "other", 0), None);
    }
}
