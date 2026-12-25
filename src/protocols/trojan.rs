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

pub fn get_header(password: &str) -> String {
    format!("{}\r\n", hex::encode(Sha224::digest(password)))
}