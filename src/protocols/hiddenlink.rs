use sha2::{Sha224, Digest};

pub const STATIC_HEADER_SIZE: usize = 1 + 1 + 2; // flags + name length + HTTP request size
pub const HEADER_SUFFIX: &[u8] = "hiddenlink!".as_bytes();

const HEADER_PREFIX: &str = "POST /hiddenlink/";

pub fn get_secret_header(secret: &str) -> Vec<u8> {
    format!("{HEADER_PREFIX}v1/connect?secret={} HTTP/1.1\r\n", hex::encode(Sha224::digest(secret))).into_bytes()
}

pub fn matches(payload: &[u8]) -> bool {
    payload.starts_with(HEADER_PREFIX.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_matching() {
        let some_data = b"some data";
        assert!(!matches(some_data));

        let mut payload = get_secret_header("secret");
        assert!(matches(&payload));

        payload.extend_from_slice(some_data);
        assert!(matches(&payload));
    }
}