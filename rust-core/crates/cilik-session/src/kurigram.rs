use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use grammers_session::types::DcOption;
use std::collections::HashMap;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV4, SocketAddrV6};
use thiserror::Error;

/// Pyrogram v2 / Kurigram session string layout: `>B I ? 256s Q ?` = 271 bytes.
pub const PYROGRAM_V2_LEN: usize = 271;
/// Pyrogram v1 (64-bit user_id): `>B ? 256s Q ?` = 267 bytes.
pub const PYROGRAM_V1_64_LEN: usize = 267;
/// Pyrogram v1 legacy (32-bit user_id): `>B ? 256s I ?` = 263 bytes.
pub const PYROGRAM_V1_32_LEN: usize = 263;

#[derive(Debug, Error)]
pub enum SessionDecodeError {
    #[error("Invalid base64 session string: {0}")]
    Base64(String),
    #[error("Unsupported Pyrogram/Kurigram session length: {0} bytes (expected 263, 267, or 271)")]
    UnsupportedLength(usize),
    #[error("Invalid Telegram DC ID: {0} (expected 1..=5)")]
    InvalidDcId(u8),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedKurigramSession {
    pub dc_id: u8,
    pub api_id: u32,
    pub test_mode: bool,
    pub auth_key: [u8; 256],
    pub user_id: u64,
    pub is_bot: bool,
}

/// Decode a Pyrogram/Kurigram `session_string` into its raw MTProto authorization fields.
/// Enables seamless zero-OTP migration of all existing customers from Python to Rust.
pub fn decode_kurigram_session(session_string: &str) -> Result<DecodedKurigramSession, SessionDecodeError> {
    let trimmed = session_string.trim();
    let bytes = URL_SAFE_NO_PAD
        .decode(trimmed)
        .or_else(|_| URL_SAFE.decode(trimmed))
        .map_err(|e| SessionDecodeError::Base64(e.to_string()))?;

    match bytes.len() {
        PYROGRAM_V2_LEN => {
            let dc_id = bytes[0];
            validate_dc_id(dc_id)?;
            let api_id = u32::from_be_bytes(bytes[1..5].try_into().unwrap());
            let test_mode = bytes[5] != 0;
            let auth_key: [u8; 256] = bytes[6..262].try_into().unwrap();
            let user_id = u64::from_be_bytes(bytes[262..270].try_into().unwrap());
            let is_bot = bytes[270] != 0;
            Ok(DecodedKurigramSession {
                dc_id,
                api_id,
                test_mode,
                auth_key,
                user_id,
                is_bot,
            })
        }
        PYROGRAM_V1_64_LEN => {
            let dc_id = bytes[0];
            validate_dc_id(dc_id)?;
            let test_mode = bytes[1] != 0;
            let auth_key: [u8; 256] = bytes[2..258].try_into().unwrap();
            let user_id = u64::from_be_bytes(bytes[258..266].try_into().unwrap());
            let is_bot = bytes[266] != 0;
            Ok(DecodedKurigramSession {
                dc_id,
                api_id: 0,
                test_mode,
                auth_key,
                user_id,
                is_bot,
            })
        }
        PYROGRAM_V1_32_LEN => {
            let dc_id = bytes[0];
            validate_dc_id(dc_id)?;
            let test_mode = bytes[1] != 0;
            let auth_key: [u8; 256] = bytes[2..258].try_into().unwrap();
            let user_id = u32::from_be_bytes(bytes[258..262].try_into().unwrap()) as u64;
            let is_bot = bytes[262] != 0;
            Ok(DecodedKurigramSession {
                dc_id,
                api_id: 0,
                test_mode,
                auth_key,
                user_id,
                is_bot,
            })
        }
        other => Err(SessionDecodeError::UnsupportedLength(other)),
    }
}

/// Encode credentials back into a Pyrogram v2 / Kurigram-compatible `session_string`
/// so MongoDB remains 100% backward-compatible with legacy tools.
pub fn encode_kurigram_session(session: &DecodedKurigramSession) -> String {
    let mut buf = Vec::with_capacity(PYROGRAM_V2_LEN);
    buf.push(session.dc_id);
    buf.extend_from_slice(&session.api_id.to_be_bytes());
    buf.push(u8::from(session.test_mode));
    buf.extend_from_slice(&session.auth_key);
    buf.extend_from_slice(&session.user_id.to_be_bytes());
    buf.push(u8::from(session.is_bot));
    URL_SAFE_NO_PAD.encode(&buf)
}

fn validate_dc_id(dc_id: u8) -> Result<(), SessionDecodeError> {
    if (1..=5).contains(&dc_id) {
        Ok(())
    } else {
        Err(SessionDecodeError::InvalidDcId(dc_id))
    }
}

/// Build the Telegram DC map (DC1-DC5) injecting the migrated `auth_key` on `home_dc`.
pub fn telegram_dc_options(
    test_mode: bool,
    home_dc: u8,
    auth_key: [u8; 256],
) -> HashMap<i32, DcOption> {
    let prod_dcs: [(i32, Ipv4Addr, Ipv6Addr); 5] = [
        (
            1,
            Ipv4Addr::new(149, 154, 175, 53),
            "2001:b28:f23d:f001::a".parse().unwrap(),
        ),
        (
            2,
            Ipv4Addr::new(149, 154, 167, 51),
            "2001:67c:4e8:f002::a".parse().unwrap(),
        ),
        (
            3,
            Ipv4Addr::new(149, 154, 175, 100),
            "2001:b28:f23d:f003::a".parse().unwrap(),
        ),
        (
            4,
            Ipv4Addr::new(149, 154, 167, 91),
            "2001:67c:4e8:f004::a".parse().unwrap(),
        ),
        (
            5,
            Ipv4Addr::new(91, 108, 56, 130),
            "2001:b28:f23f:f005::a".parse().unwrap(),
        ),
    ];

    let test_dcs: [(i32, Ipv4Addr, Ipv6Addr); 3] = [
        (
            1,
            Ipv4Addr::new(149, 154, 175, 10),
            "2001:b28:f23d:f001::e".parse().unwrap(),
        ),
        (
            2,
            Ipv4Addr::new(149, 154, 167, 40),
            "2001:67c:4e8:f002::e".parse().unwrap(),
        ),
        (
            3,
            Ipv4Addr::new(149, 154, 175, 117),
            "2001:b28:f23d:f003::e".parse().unwrap(),
        ),
    ];

    let entries: &[(i32, Ipv4Addr, Ipv6Addr)] = if test_mode { &test_dcs } else { &prod_dcs };
    let mut map = HashMap::with_capacity(entries.len());

    for &(id, v4, v6) in entries {
        map.insert(
            id,
            DcOption {
                id,
                ipv4: SocketAddrV4::new(v4, 443),
                ipv6: SocketAddrV6::new(v6, 443, 0, 0),
                auth_key: if id == home_dc as i32 {
                    Some(auth_key)
                } else {
                    None
                },
            },
        );
    }

    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_kurigram_v2_session() {
        let mut key = [0u8; 256];
        for (i, byte) in key.iter_mut().enumerate() {
            *byte = (i as u8).wrapping_mul(7).wrapping_add(13);
        }
        let original = DecodedKurigramSession {
            dc_id: 5,
            api_id: 7538304,
            test_mode: false,
            auth_key: key,
            user_id: 1784606556,
            is_bot: false,
        };
        let encoded = encode_kurigram_session(&original);
        let decoded = decode_kurigram_session(&encoded).expect("valid v2 session");
        assert_eq!(original, decoded);
    }

    #[test]
    fn decodes_legacy_v1_32bit_session() {
        let mut raw = Vec::with_capacity(PYROGRAM_V1_32_LEN);
        raw.push(5); // dc_id
        raw.push(0); // test_mode
        raw.extend_from_slice(&[0xAB; 256]);
        raw.extend_from_slice(&123456789u32.to_be_bytes());
        raw.push(0); // is_bot

        let encoded = URL_SAFE_NO_PAD.encode(&raw);
        let decoded = decode_kurigram_session(&encoded).expect("valid v1 session");
        assert_eq!(decoded.dc_id, 5);
        assert_eq!(decoded.user_id, 123456789);
        assert_eq!(decoded.auth_key, [0xAB; 256]);
    }

    #[test]
    fn rejects_invalid_dc_and_length() {
        assert!(matches!(
            decode_kurigram_session("AAAA"),
            Err(SessionDecodeError::UnsupportedLength(_))
        ));

        let mut bad_dc = DecodedKurigramSession {
            dc_id: 9,
            api_id: 1,
            test_mode: false,
            auth_key: [1u8; 256],
            user_id: 42,
            is_bot: false,
        };
        let encoded = encode_kurigram_session(&bad_dc);
        assert!(matches!(
            decode_kurigram_session(&encoded),
            Err(SessionDecodeError::InvalidDcId(9))
        ));
        bad_dc.dc_id = 1;
        assert!(decode_kurigram_session(&encode_kurigram_session(&bad_dc)).is_ok());
    }
}
