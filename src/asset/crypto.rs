use super::Network;

/// Asset symbols in the launch catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Asset {
    Usdt,
    Usdc,
    Trx,
}

impl Asset {
    #[must_use]
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::Usdt => "USDT",
            Self::Usdc => "USDC",
            Self::Trx => "TRX",
        }
    }

    /// Launch assets supported on this network.
    #[must_use]
    pub const fn supports(self, network: Network) -> bool {
        super::find_pair(network, self).is_some()
    }

    /// Base-unit precision for supported launch pairs.
    #[must_use]
    pub const fn decimals(self, network: Network) -> u8 {
        match super::find_pair(network, self) {
            Some(pair) => pair.decimals,
            // Preserve the original precision accessor for unsupported pairs.
            None => 6,
        }
    }

    #[must_use]
    pub const fn is_native(self) -> bool {
        matches!(self, Self::Trx)
    }

    /// Parses the wire symbol.
    ///
    /// # Errors
    ///
    /// Returns an error when the symbol is outside the launch catalog.
    pub fn parse(input: &str) -> Result<Self, AssetError> {
        match input.trim() {
            "USDT" => Ok(Self::Usdt),
            "USDC" => Ok(Self::Usdc),
            "TRX" => Ok(Self::Trx),
            _ => Err(AssetError::Unknown),
        }
    }
}

impl std::fmt::Display for Asset {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.symbol())
    }
}

/// Why an asset symbol was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AssetError {
    #[error("asset is not enabled")]
    Unknown,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_assets_are_validated_per_network() {
        assert!(Asset::Usdt.supports(Network::TronMainnet));
        assert!(Asset::Trx.supports(Network::TronNile));
        assert!(Asset::Usdc.supports(Network::Base));
        assert!(Asset::Usdt.supports(Network::Base));
        assert!(!Asset::Trx.supports(Network::Base));
        assert!(!Asset::Usdc.supports(Network::TronMainnet));
    }
}
