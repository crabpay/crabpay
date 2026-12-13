//! Fiat denominations supported by Checkout.

// CoinGecko /simple/price fiat list intersected with SIX ISO 4217 List One
// (2026-09-17). Historical VEF and BGN are absent from the active ISO list.
// Keep these sorted by code for the binary search.
pub(crate) const CURRENCIES: &[(&str, u8)] = &[
    ("aed", 2),
    ("amd", 2),
    ("aoa", 2),
    ("ars", 2),
    ("aud", 2),
    ("azn", 2),
    ("bam", 2),
    ("bdt", 2),
    ("bhd", 3),
    ("bmd", 2),
    ("bob", 2),
    ("brl", 2),
    ("cad", 2),
    ("chf", 2),
    ("clp", 0),
    ("cny", 2),
    ("cop", 2),
    ("crc", 2),
    ("czk", 2),
    ("dkk", 2),
    ("dop", 2),
    ("egp", 2),
    ("etb", 2),
    ("eur", 2),
    ("gbp", 2),
    ("gel", 2),
    ("ghs", 2),
    ("gtq", 2),
    ("hkd", 2),
    ("hnl", 2),
    ("huf", 2),
    ("idr", 2),
    ("ils", 2),
    ("inr", 2),
    ("isk", 0),
    ("jmd", 2),
    ("jod", 3),
    ("jpy", 0),
    ("kes", 2),
    ("khr", 2),
    ("krw", 0),
    ("kwd", 3),
    ("kzt", 2),
    ("lbp", 2),
    ("lkr", 2),
    ("mad", 2),
    ("mdl", 2),
    ("mga", 2),
    ("mmk", 2),
    ("mxn", 2),
    ("myr", 2),
    ("ngn", 2),
    ("nok", 2),
    ("nzd", 2),
    ("pen", 2),
    ("pgk", 2),
    ("php", 2),
    ("pkr", 2),
    ("pln", 2),
    ("ron", 2),
    ("rub", 2),
    ("sar", 2),
    ("sek", 2),
    ("sgd", 2),
    ("svc", 2),
    ("thb", 2),
    ("try", 2),
    ("twd", 2),
    ("uah", 2),
    ("ugx", 0),
    ("usd", 2),
    ("uyu", 2),
    ("uzs", 2),
    ("vnd", 0),
    ("xaf", 0),
    ("xof", 0),
    ("zar", 2),
    ("zmw", 2),
];

pub(crate) const USDC_MINOR_UNITS: u8 = 2;

pub(crate) fn pricing_minor_units(currency: &str) -> Option<u8> {
    if currency == "usdc" {
        // Preserve the existing Checkout denomination for stablecoin pricing.
        return Some(USDC_MINOR_UNITS);
    }
    CURRENCIES
        .binary_search_by_key(&currency, |&(code, _)| code)
        .ok()
        .map(|index| CURRENCIES[index].1)
}
