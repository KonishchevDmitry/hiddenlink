// See https://trojan-gfw.github.io/trojan/protocol.html for details

use std::net::SocketAddr;

use serde::{Serialize, Deserialize};
use sha2::{Sha224, Digest};
use validator::{Validate, ValidationError};

#[derive(Clone, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct TrojanConfig {
    pub address: SocketAddr,
    #[validate(length(min = 1, message = "At least one password must be specified"))]
    #[validate(custom(function = "validate_passwords"))]
    pub passwords: Vec<String>,
}

fn validate_passwords(passwords: &[String]) -> Result<(), ValidationError> {
    if passwords.iter().any(String::is_empty) {
        return Err(ValidationError::new("empty_password").with_message(
            "Passwords must not be empty".into()));
    }
    Ok(())
}

pub fn get_header(password: &str) -> String {
    format!("{}\r\n", hex::encode(Sha224::digest(password)))
}