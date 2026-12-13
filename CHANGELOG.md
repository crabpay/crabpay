# Changelog

## 0.1.0 (unreleased)

First self-hosted release candidate for merchant testing.

- Hosted checkout locks the quote and receiving address when a buyer selects a payment option. The dashboard previews token amounts before creating a link.
- TRON supports USDT and TRX. Base supports USDC and opt-in Bridged USDT. Each paid order uses a dedicated address. Transfers outside the expected amount or payment window go to review.
- Merchants can price orders in USDC or 78 fiat currencies, set fixed rates across selected networks, and monitor automatic quotes.
- The dashboard includes receipt trends by asset, order search and CSV export, API key rotation, address inventory, and webhook delivery history.
- PostgreSQL and SQLite deployments use one API and one worker. Back up before upgrading and keep both processes on the same version.
- The default local checkout origin now matches the API on port 8080. Set `PUBLIC_BASE_URL` explicitly for any other origin.

See the [release checklist](docs/release/README.md) before deploying. This build has outstanding integration and dependency checks.
