/// A TRON base58check address. The payload is the version byte `0x41` plus 20 bytes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TronAddress(String);

impl TronAddress {
    /// Checks base58check and the TRON version byte.
    ///
    /// # Errors
    ///
    /// Returns an error when the text is not a 34-character TRON address.
    pub fn parse(input: &str) -> Result<Self, AddressError> {
        let input = input.trim();
        if input.len() != 34 {
            return Err(AddressError::Invalid);
        }
        let decoded = bs58::decode(input)
            .with_check(Some(TRON_VERSION))
            .into_vec()
            .map_err(|_| AddressError::Invalid)?;
        if decoded.len() != 21 || decoded[0] != TRON_VERSION {
            return Err(AddressError::Invalid);
        }
        Ok(Self(input.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for TronAddress {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// A public address validated for the selected network family.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ReceivingAddress(String);

impl ReceivingAddress {
    /// Parses a receiving address, normalizing EVM hex to lowercase.
    ///
    /// # Errors
    ///
    /// Returns an error when the input is invalid for the selected network.
    pub fn parse(network: crate::asset::Network, input: &str) -> Result<Self, AddressError> {
        if network.is_tron() {
            return TronAddress::parse(input).map(Self::from);
        }
        let input = input.trim();
        let hex = input
            .strip_prefix("0x")
            .or_else(|| input.strip_prefix("0X"));
        let Some(hex) = hex.filter(|value| {
            value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
        }) else {
            return Err(AddressError::Invalid);
        };
        Ok(Self(format!("0x{}", hex.to_ascii_lowercase())))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<TronAddress> for ReceivingAddress {
    fn from(address: TronAddress) -> Self {
        Self(address.0)
    }
}

const TRON_VERSION: u8 = 0x41;

/// Why an address was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AddressError {
    #[error("address is not a TRON base58check address")]
    Invalid,
}

#[cfg(test)]
mod tests {
    use super::*;

    const USDT_MAINNET: &str = "TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t";

    #[test]
    fn accepts_mainnet_usdt_contract() {
        let address = TronAddress::parse(USDT_MAINNET).unwrap();
        assert_eq!(address.as_str(), USDT_MAINNET);
    }

    #[test]
    fn rejects_checksum_and_shape_errors() {
        let mut broken = String::from(USDT_MAINNET);
        broken.pop();
        broken.push('s');
        assert_eq!(TronAddress::parse(&broken), Err(AddressError::Invalid));
        assert_eq!(TronAddress::parse("T123"), Err(AddressError::Invalid));
        assert_eq!(
            TronAddress::parse("0x0000000000000000000000000000000000000000"),
            Err(AddressError::Invalid)
        );
        assert_eq!(TronAddress::parse(""), Err(AddressError::Invalid));
    }

    #[test]
    fn roundtrips_a_generated_address() {
        let mut payload = vec![TRON_VERSION];
        payload.extend(std::iter::repeat_n(0xab, 20));
        let encoded = bs58::encode(&payload).with_check().into_string();
        let parsed = TronAddress::parse(&encoded).unwrap();
        assert_eq!(parsed.as_str(), encoded);
    }
}
