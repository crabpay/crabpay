use hmac::{Hmac, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// `CrabPay-Signature` over `timestamp + "." + raw_body`.
#[must_use]
pub fn sign(secret: &str, timestamp: i64, body: &str) -> String {
    let signed = format!("{timestamp}.{body}");
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC-SHA256 accepts any key length");
    mac.update(signed.as_bytes());
    let digest = mac.finalize().into_bytes();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        hex.push(HEX[usize::from(byte >> 4)] as char);
        hex.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    format!("t={timestamp},v1={hex}")
}

const HEX: &[u8; 16] = b"0123456789abcdef";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_covers_timestamp_and_body() {
        let header = sign("whsec_test", 1_700_000_000, "{\"ok\":true}");
        assert!(header.starts_with("t=1700000000,v1="));
        assert_ne!(header, sign("whsec_test", 1_700_000_000, "{\"ok\":false}"));
        assert_ne!(header, sign("whsec_other", 1_700_000_000, "{\"ok\":true}"));
    }
}
