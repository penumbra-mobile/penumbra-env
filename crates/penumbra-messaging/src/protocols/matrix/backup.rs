//! Matrix SSSS Recovery Key & Key Backup (m.megolm_backup.v1.curve25519-aes-sha2) restore.

use aes::cipher::{BlockCipherEncrypt, KeyInit};
use aes::Aes256;
use base64::Engine;
use hkdf::Hkdf;
use hmac::{Hmac, KeyInit as HmacKeyInit, Mac};
use serde_json::Value;
use sha2::Sha256;
use vodozemac::pk_encryption::{Message, PkDecryption};
use vodozemac::Curve25519SecretKey;

use crate::protocols::matrix::{
    encode_path_component, ensure_session, find_account, find_any_matrix_account, http_agent,
    matrix_crypto, parse_matrix_response, redecrypt_waiting_messages, MatrixSession,
};

const BASE58_ALPHABET: &[u8; 58] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
const RECOVERY_PREFIX: [u8; 2] = [0x8B, 0x01];

fn decode_base58(input: &str) -> Result<Vec<u8>, String> {
    let clean: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    if clean.is_empty() {
        return Err("Recovery key is empty".to_string());
    }
    let mut bytes = vec![0u8];
    for ch in clean.bytes() {
        let val = BASE58_ALPHABET
            .iter()
            .position(|&b| b == ch)
            .ok_or_else(|| format!("Invalid Base58 character '{}'", ch as char))?;
        let mut carry = val as u32;
        for b in bytes.iter_mut().rev() {
            carry += (*b as u32) * 58;
            *b = (carry & 0xff) as u8;
            carry >>= 8;
        }
        while carry > 0 {
            bytes.insert(0, (carry & 0xff) as u8);
            carry >>= 8;
        }
    }
    let leading_zeros = clean.bytes().take_while(|&b| b == b'1').count();
    let trimmed: Vec<u8> = bytes.into_iter().skip_while(|&b| b == 0).collect();
    let mut out = vec![0u8; leading_zeros];
    out.extend_from_slice(&trimmed);
    Ok(out)
}

pub fn decode_recovery_key(input: &str) -> Result<[u8; 32], String> {
    let raw = decode_base58(input)?;
    if raw.len() != 35 {
        return Err(format!(
            "Invalid recovery key length ({} bytes, expected 35)",
            raw.len()
        ));
    }
    if raw[0..2] != RECOVERY_PREFIX {
        return Err("Invalid recovery key prefix (expected Es...)".to_string());
    }
    let parity = raw[0..34].iter().fold(0u8, |acc, b| acc ^ b);
    if parity != raw[34] {
        return Err("Recovery key checksum mismatch".to_string());
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(&raw[2..34]);
    Ok(key)
}

fn decrypt_ssss_secret(key: &[u8; 32], secret_name: &str, enc_obj: &Value) -> Result<String, String> {
    let iv_b64 = enc_obj["iv"].as_str().ok_or("Missing SSSS iv")?;
    let ct_b64 = enc_obj["ciphertext"].as_str().ok_or("Missing SSSS ciphertext")?;
    let mac_b64 = enc_obj["mac"].as_str().ok_or("Missing SSSS mac")?;

    let iv_bytes = base64::engine::general_purpose::STANDARD
        .decode(iv_b64)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(iv_b64))
        .map_err(|e| format!("Invalid SSSS iv: {e}"))?;
    let mut ct_bytes = base64::engine::general_purpose::STANDARD
        .decode(ct_b64)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(ct_b64))
        .map_err(|e| format!("Invalid SSSS ciphertext: {e}"))?;
    let mac_bytes = base64::engine::general_purpose::STANDARD
        .decode(mac_b64)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(mac_b64))
        .map_err(|e| format!("Invalid SSSS mac: {e}"))?;

    if iv_bytes.len() != 16 {
        return Err("Invalid SSSS iv length".to_string());
    }
    let hk = Hkdf::<Sha256>::new(Some(&[0u8; 32]), key);
    let mut derived = [0u8; 64];
    hk.expand(secret_name.as_bytes(), &mut derived)
        .map_err(|_| "HKDF expand failed".to_string())?;
    let aes_key = &derived[0..32];
    let hmac_key = &derived[32..64];

    let mut mac = <Hmac<Sha256> as HmacKeyInit>::new_from_slice(hmac_key)
        .map_err(|_| "HMAC init failed".to_string())?;
    mac.update(&ct_bytes);
    mac.verify_slice(&mac_bytes)
        .map_err(|_| "Recovery key does not match SSSS secret MAC".to_string())?;

    let cipher = Aes256::new_from_slice(aes_key).map_err(|_| "AES init failed".to_string())?;
    let mut counter = u128::from_be_bytes(iv_bytes.try_into().map_err(|_| "IV error")?);
    for chunk in ct_bytes.chunks_mut(16) {
        let mut block = aes::cipher::Array::from(counter.to_be_bytes());
        cipher.encrypt_block(&mut block);
        for (c, k) in chunk.iter_mut().zip(block.iter()) {
            *c ^= *k;
        }
        counter = counter.wrapping_add(1);
    }
    String::from_utf8(ct_bytes).map_err(|e| format!("Invalid UTF-8 secret: {e}"))
}

fn resolve_backup_decryption_key(
    agent: &ureq::Agent,
    homeserver: &str,
    user_id: &str,
    token: &str,
    recovery_key: &str,
) -> Result<PkDecryption, String> {
    let raw_key = decode_recovery_key(recovery_key)?;
    let url = format!(
        "{}/_matrix/client/v3/user/{}/account_data/m.megolm_backup.v1",
        homeserver.trim_end_matches('/'),
        encode_path_component(user_id)
    );
    if let Ok(resp) = agent
        .get(&url)
        .header("Authorization", &format!("Bearer {token}"))
        .call()
    {
        if resp.status().as_u16() < 400 {
            if let Ok(v) = resp.into_body().read_json::<Value>() {
                if let Some(encrypted_map) = v.get("encrypted").and_then(|e| e.as_object()) {
                    for (_key_id, enc_obj) in encrypted_map {
                        if let Ok(secret_b64) =
                            decrypt_ssss_secret(&raw_key, "m.megolm_backup.v1", enc_obj)
                        {
                            if let Ok(sec_bytes) = base64::engine::general_purpose::STANDARD
                                .decode(secret_b64.trim())
                                .or_else(|_| {
                                    base64::engine::general_purpose::STANDARD_NO_PAD
                                        .decode(secret_b64.trim())
                                })
                            {
                                if let Ok(arr) = <[u8; 32]>::try_from(sec_bytes.as_slice()) {
                                    let sk = Curve25519SecretKey::from_slice(&arr);
                                    return Ok(PkDecryption::from_key(sk));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let sk = Curve25519SecretKey::from_slice(&raw_key);
    Ok(PkDecryption::from_key(sk))
}

pub fn restore_backup_with_recovery_key(
    account_id: &str,
    recovery_key: &str,
) -> Result<String, String> {
    let acc = find_account(account_id)
        .or_else(find_any_matrix_account)
        .ok_or_else(|| "No Matrix account configured".to_string())?;
    let sess = ensure_session(&acc)?;
    let agent = http_agent();

    let pk = resolve_backup_decryption_key(
        &agent,
        &sess.homeserver,
        &sess.user_id,
        &sess.access_token,
        recovery_key,
    )?;
    restore_backup_with_pk(&sess, &agent, pk)
}

/// Restore the Matrix room-key backup using a raw base64 `m.megolm_backup.v1` secret
/// received from another verified device via `m.secret.send`.
pub fn restore_backup_with_secret_b64(account_id: &str, secret_b64: &str) -> Result<String, String> {
    let acc = find_account(account_id)
        .or_else(find_any_matrix_account)
        .ok_or_else(|| "No Matrix account configured".to_string())?;
    let sess = ensure_session(&acc)?;
    let agent = http_agent();

    let sec_bytes = base64::engine::general_purpose::STANDARD
        .decode(secret_b64.trim())
        .or_else(|_| {
            base64::engine::general_purpose::STANDARD_NO_PAD.decode(secret_b64.trim())
        })
        .map_err(|e| format!("Invalid backup secret base64: {e}"))?;
    let arr = <[u8; 32]>::try_from(sec_bytes.as_slice())
        .map_err(|_| "Invalid backup secret length (expected 32 bytes)".to_string())?;
    let sk = Curve25519SecretKey::from_slice(&arr);
    restore_backup_with_pk(&sess, &agent, PkDecryption::from_key(sk))
}

fn restore_backup_with_pk(
    sess: &MatrixSession,
    agent: &ureq::Agent,
    pk: PkDecryption,
) -> Result<String, String> {

    let ver_url = format!(
        "{}/_matrix/client/v3/room_keys/version",
        sess.homeserver.trim_end_matches('/')
    );
    let ver_resp = agent
        .get(&ver_url)
        .header("Authorization", &format!("Bearer {}", sess.access_token))
        .call()
        .map_err(|e| format!("Key backup version fetch failed: {e}"))?;
    let ver_json = parse_matrix_response(ver_resp, "Key backup version")?;
    let version = ver_json["version"]
        .as_str()
        .ok_or_else(|| "No server-side key backup found".to_string())?;

    let keys_url = format!(
        "{}/_matrix/client/v3/room_keys/keys?version={}",
        sess.homeserver.trim_end_matches('/'),
        encode_path_component(version)
    );
    let keys_resp = agent
        .get(&keys_url)
        .header("Authorization", &format!("Bearer {}", sess.access_token))
        .call()
        .map_err(|e| format!("Key backup download failed: {e}"))?;
    let keys_json = parse_matrix_response(keys_resp, "Key backup download")?;

    let mut to_import: Vec<(String, String, String)> = Vec::new();
    if let Some(rooms) = keys_json.get("rooms").and_then(|r| r.as_object()) {
        for (room_id, room_obj) in rooms {
            if let Some(sessions) = room_obj.get("sessions").and_then(|s| s.as_object()) {
                for (session_id, sess_obj) in sessions {
                    let sd = &sess_obj["session_data"];
                    let (Some(eph), Some(ct), Some(mac)) = (
                        sd["ephemeral"].as_str(),
                        sd["ciphertext"].as_str(),
                        sd["mac"].as_str(),
                    ) else {
                        continue;
                    };
                    if let Ok(msg) = Message::from_base64(ct, mac, eph) {
                        if let Ok(pt_bytes) = pk.decrypt(&msg) {
                            if let Ok(pt_val) = serde_json::from_slice::<Value>(&pt_bytes) {
                                if let Some(sk) = pt_val["session_key"].as_str() {
                                    to_import.push((
                                        room_id.clone(),
                                        session_id.clone(),
                                        sk.to_string(),
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let imported = matrix_crypto::import_megolm_backup_sessions(&sess.account_id, &to_import);
    let redecrypted = redecrypt_waiting_messages(&sess.account_id);
    if imported == 0 && !to_import.is_empty() {
        return Ok(format!(
            "Checked {} backup sessions · {} new messages unlocked",
            to_import.len(),
            redecrypted
        ));
    }
    if imported == 0 {
        return Err("No matching keys decrypted — check your Recovery Key".to_string());
    }
    Ok(format!(
        "Restored {imported} room keys · unlocked {redecrypted} encrypted messages"
    ))
}

#[cfg(test)]
mod tests {
    use super::decode_recovery_key;

    #[test]
    fn test_decode_matrix_recovery_key_vector() {
        let key = decode_recovery_key("EsTcLW2KPGiFwKEA3As5g5c4BXwkqeeJZJV8Q9fugUMNUE4d")
            .expect("valid Matrix recovery key test vector");
        assert_eq!(key.len(), 32);
    }
}
