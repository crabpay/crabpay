/// Networks the gateway can be configured for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Network {
    TronMainnet,
    TronNile,
    Base,
}

impl Network {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TronMainnet => "tron-mainnet",
            Self::TronNile => "tron-nile",
            Self::Base => "base",
        }
    }

    #[must_use]
    pub const fn is_tron(self) -> bool {
        matches!(self, Self::TronMainnet | Self::TronNile)
    }

    /// Parses an API network name. Short config aliases are not accepted here.
    ///
    /// # Errors
    ///
    /// Returns an error when `input` is not a known network.
    pub fn from_wire(input: &str) -> Result<Self, NetworkError> {
        match input.trim() {
            "tron-mainnet" => Ok(Self::TronMainnet),
            "tron-nile" => Ok(Self::TronNile),
            "base" => Ok(Self::Base),
            _ => Err(NetworkError::Unknown),
        }
    }

    /// Parses `TRON_NETWORK`, including the short names in `.env.example`.
    ///
    /// # Errors
    ///
    /// Returns an error when the value is not a known TRON network.
    pub fn from_config(input: &str) -> Result<Self, NetworkError> {
        match input.trim().to_ascii_lowercase().as_str() {
            "tron-mainnet" | "mainnet" => Ok(Self::TronMainnet),
            "tron-nile" | "nile" => Ok(Self::TronNile),
            _ => Err(NetworkError::Unknown),
        }
    }
}

impl std::fmt::Display for Network {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Why a network name was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NetworkError {
    #[error("network is not supported")]
    Unknown,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_names_are_strict_and_config_names_have_aliases() {
        assert_eq!(Network::from_wire("tron-nile").unwrap(), Network::TronNile);
        assert_eq!(Network::from_wire("nile"), Err(NetworkError::Unknown));
        assert_eq!(Network::from_config("nile").unwrap(), Network::TronNile);
        assert_eq!(
            Network::from_config("MAINNET").unwrap(),
            Network::TronMainnet
        );
    }
}
