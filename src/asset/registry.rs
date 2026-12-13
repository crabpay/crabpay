use super::{Asset, Network};

/// Launch pair shown to a merchant or buyer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AssetPair {
    pub network: Network,
    pub asset: Asset,
    pub chain_id: Option<u64>,
    pub decimals: u8,
    default_contract: Option<&'static str>,
}

/// Receiving pairs a checkout session can offer.
#[must_use]
pub(crate) const fn launch_pairs() -> &'static [AssetPair] {
    PAIRS
}

const PAIRS: &[AssetPair] = &[
    AssetPair {
        network: Network::TronMainnet,
        asset: Asset::Usdt,
        chain_id: None,
        decimals: 6,
        default_contract: Some("TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t"),
    },
    AssetPair {
        network: Network::TronNile,
        asset: Asset::Usdt,
        chain_id: None,
        decimals: 6,
        default_contract: Some("TXYZopYRdj2D9XRtbG411XZZ3kM5VkAeBf"),
    },
    AssetPair {
        network: Network::TronMainnet,
        asset: Asset::Trx,
        chain_id: None,
        decimals: 6,
        default_contract: None,
    },
    AssetPair {
        network: Network::TronNile,
        asset: Asset::Trx,
        chain_id: None,
        decimals: 6,
        default_contract: None,
    },
    AssetPair {
        network: Network::Base,
        asset: Asset::Usdc,
        chain_id: Some(8453),
        decimals: 6,
        default_contract: Some("0x833589fcd6edb6e08f4c7c32d4f71b54bda02913"),
    },
    AssetPair {
        network: Network::Base,
        asset: Asset::Usdt,
        chain_id: Some(8453),
        decimals: 6,
        // Bridged Tether USD on Base.
        default_contract: Some("0xfde4c96c8593536e31f229ea8f37b2ada2699bb2"),
    },
];

#[must_use]
pub(crate) const fn find_pair(network: Network, asset: Asset) -> Option<&'static AssetPair> {
    let pairs = launch_pairs();
    let mut index = 0;
    while index < pairs.len() {
        let pair = &pairs[index];
        if pair.network as usize == network as usize && pair.asset as usize == asset as usize {
            return Some(pair);
        }
        index += 1;
    }
    None
}

impl AssetPair {
    pub(crate) fn has_default_parity(&self) -> bool {
        matches!(self.asset, Asset::Usdt | Asset::Usdc)
    }

    pub(crate) fn contract_address<'a>(
        &self,
        tron_usdt_override: Option<&'a str>,
    ) -> Option<&'a str> {
        if self.network.is_tron() && self.asset == Asset::Usdt {
            tron_usdt_override.or(self.default_contract)
        } else {
            self.default_contract
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contract_override_only_applies_to_tron_usdt() {
        let tron_usdt = find_pair(Network::TronNile, Asset::Usdt).unwrap();
        let tron_native = find_pair(Network::TronNile, Asset::Trx).unwrap();
        let base_usdc = find_pair(Network::Base, Asset::Usdc).unwrap();
        let configured = Some("configured TRON contract");

        assert_eq!(tron_usdt.contract_address(configured), configured);
        assert_eq!(tron_native.contract_address(configured), None);
        assert_eq!(
            base_usdc.contract_address(configured),
            base_usdc.contract_address(None)
        );
    }
}
