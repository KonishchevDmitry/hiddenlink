use sha2::{Sha224, Digest};

pub const MIN_SECRET_LEN: u64 = 10;

pub const STATIC_HEADER_SIZE: usize = 1 + 1 + 2; // flags + name length + HTTP request size
pub const HEADER_SUFFIX: &[u8] = "hiddenlink!".as_bytes();

pub fn encode_secret_for_http1(secret: &str) -> Vec<u8> {
    format!("POST /hiddenlink/v1/connect?secret={} HTTP/1.1\r\n", hex::encode(Sha224::digest(secret))).into_bytes()
}