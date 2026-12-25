// See https://trojan-gfw.github.io/trojan/protocol.html for details

use std::net::SocketAddr;

use serde::{Serialize, Deserialize};
use sha2::{Sha224, Digest};
use validator::{Validate, ValidationError};

use crate::protocols;

#[derive(Clone, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct TrojanConfig {
    pub address: SocketAddr,
    #[validate(length(min = 1, message = "At least one password must be specified"))]
    #[validate(custom(function = "validate_passwords"))]
    pub passwords: Vec<String>,
}

fn validate_passwords(passwords: &[String]) -> Result<(), ValidationError> {
    for password in passwords {
        if password.len() < protocols::MIN_SECRET_LEN as usize {
            return Err(ValidationError::new("short_password").with_message(
                "Password is too short".into()));
        }
    }
    Ok(())
}

pub fn get_secret_header(password: &str) -> Vec<u8> {
    format!("{}\r\n", hex::encode(Sha224::digest(password))).into_bytes()
}

pub fn matches(payload: &[u8]) -> bool {
    let Some((hash, rest)) = payload.split_at_checked(Sha224::output_size() * 2) else {
        return false;
    };
    rest.starts_with(b"\r\n") && hash.iter().all(|&byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_matching() {
        let header = get_secret_header("password");
        let header_size = header.len();

        let mut payload = header;
        payload.extend_from_slice(b"some data");

        // Check all variants of partially read payload
        for size in 0..=payload.len() {
            assert_eq!(matches(&payload[..size]), size >= header_size);
        }

        // Check payload modification
        for index in 0..payload.len() {
            let data = payload[index];
            payload[index] = b'A';
            assert_eq!(matches(&payload), index >= header_size);
            payload[index] = data;
        }
    }
}