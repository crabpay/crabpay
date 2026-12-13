/// Crockford base32 used by ULIDs, without I, L, O, and U.
const CROCKFORD: &[u8] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// A merchant identifier: `mch_` plus a ULID.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MerchantId(String);

impl MerchantId {
    /// # Errors
    ///
    /// Returns an error when the value is not `mch_` plus a 26-character ULID.
    pub fn parse(input: &str) -> Result<Self, IdError> {
        parse_ulid_id("mch_", input).map(Self)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for MerchantId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// A payment identifier: `pay_` plus a ULID.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PaymentId(String);

impl PaymentId {
    /// # Errors
    ///
    /// Returns an error when the value is not `pay_` plus a 26-character ULID.
    pub fn parse(input: &str) -> Result<Self, IdError> {
        parse_ulid_id("pay_", input).map(Self)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for PaymentId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Unguessable checkout session token: `cs_` plus 32 hex characters.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CheckoutToken(String);

impl CheckoutToken {
    /// # Errors
    ///
    /// Returns an error when the value is not `cs_` plus 32 hex characters.
    pub fn parse(input: &str) -> Result<Self, IdError> {
        let input = input.trim();
        let Some(body) = input.strip_prefix("cs_") else {
            return Err(IdError::Prefix);
        };
        if body.len() != 32 || !body.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(IdError::Body);
        }
        Ok(Self(format!("cs_{}", body.to_ascii_lowercase())))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for CheckoutToken {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Merchant-supplied order reference. This is not a secret.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ExternalId(String);

impl ExternalId {
    /// # Errors
    ///
    /// Returns an error when the value is empty, longer than 128 characters,
    /// or contains a control character.
    pub fn parse(input: &str) -> Result<Self, IdError> {
        let input = input.trim();
        if input.is_empty() || input.len() > 128 || input.chars().any(char::is_control) {
            return Err(IdError::Body);
        }
        Ok(Self(input.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ExternalId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Idempotency key supplied by the merchant API client.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct IdempotencyKey(String);

impl IdempotencyKey {
    /// # Errors
    ///
    /// Returns an error when the key is empty, longer than 255 characters,
    /// or contains whitespace or non-ASCII bytes.
    pub fn parse(input: &str) -> Result<Self, IdError> {
        let input = input.trim();
        if input.is_empty()
            || input.len() > 255
            || !input.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
        {
            return Err(IdError::Body);
        }
        Ok(Self(input.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for IdempotencyKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

fn parse_ulid_id(prefix: &str, input: &str) -> Result<String, IdError> {
    let input = input.trim();
    let Some(body) = input.strip_prefix(prefix) else {
        return Err(IdError::Prefix);
    };
    if body.len() != 26
        || !body
            .bytes()
            .all(|byte| CROCKFORD.contains(&byte.to_ascii_uppercase()))
    {
        return Err(IdError::Body);
    }
    let mut canonical = String::with_capacity(prefix.len() + 26);
    canonical.push_str(prefix);
    canonical.extend(body.chars().map(|c| c.to_ascii_uppercase()));
    Ok(canonical)
}

/// Why an identifier was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum IdError {
    #[error("identifier prefix is wrong")]
    Prefix,
    #[error("identifier body is empty, too long, or has an illegal character")]
    Body,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_canonical_ids() {
        let merchant = MerchantId::parse("mch_01d39zy06fgsctvn4t2v9pkhfz").unwrap();
        assert_eq!(merchant.as_str(), "mch_01D39ZY06FGSCTVN4T2V9PKHFZ");
        assert!(PaymentId::parse("pay_01D39ZY06FGSCTVN4T2V9PKHFZ").is_ok());
        assert_eq!(
            CheckoutToken::parse("cs_AABBCCDDEEFF00112233445566778899")
                .unwrap()
                .as_str(),
            "cs_aabbccddeeff00112233445566778899"
        );
        assert!(ExternalId::parse("order-10027").is_ok());
        assert!(IdempotencyKey::parse("order-10027").is_ok());
    }

    #[test]
    fn rejects_ambiguous_or_unsafe_ids() {
        assert_eq!(
            PaymentId::parse("pay_01D39ZY06FGSCTVN4T2V9PKHFL"),
            Err(IdError::Body)
        );
        assert_eq!(
            MerchantId::parse("pay_01D39ZY06FGSCTVN4T2V9PKHFZ"),
            Err(IdError::Prefix)
        );
        assert_eq!(CheckoutToken::parse("cs_zz"), Err(IdError::Body));
        assert_eq!(ExternalId::parse("   "), Err(IdError::Body));
        assert_eq!(IdempotencyKey::parse("has space"), Err(IdError::Body));
        assert_eq!(ExternalId::parse("line\nbreak"), Err(IdError::Body));
    }
}
