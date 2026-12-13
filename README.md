# CrabPay

**Self-hosted crypto payments on TRON and Base**

English · [简体中文](README.zh_CN.md) · [Quick start](#quick-start) · [Merchant API](#create-a-checkout-session) · [Operations](docs/operations.md)

Create a payment link in the dashboard or send customers to a hosted checkout from your app. Buyers pay directly to an address you control. CrabPay watches the chain and sends your server a signed webhook when payment completes. Your private keys stay with you.

**v0.1.0 pre-release** · [Changelog](CHANGELOG.md) · [Release checklist](docs/release/README.md)

## Quick start

**Preview checkout offline.** From the source root, run `python3 scripts/build-checkout-preview.py` and open the generated `Checkout-preview.html` in a browser. Append `#pending`, `#confirming`, `#paid`, `#review`, `#expired` or `#closed` to the file URL to inspect each state.

**Try a payment with Docker Compose.** From the source root, start an isolated SQLite demo on port 8080. The API and worker share a dedicated volume. Transfers are simulated, while automatic exchange rates use live CoinGecko data. Never send funds to preview or demo addresses.

```bash
APP_ENV=demo TRON_HTTP_URL= BASE_RPC_URL= BOOTSTRAP_API_KEY= \
  docker compose -p crabpay-demo -f docker-compose.sqlite.yml up -d --build --wait
```

1. Register at [localhost:8080/dashboard](http://localhost:8080/dashboard).
2. Choose **Orders → Create payment link** and open the link. Confirm a network and token on the buyer page.
3. Return to the order details and simulate an exact transfer. Watch the checkout update, then try an underpayment on a new order to see the review flow.

Stop the demo and retain its data with:

```bash
docker compose -p crabpay-demo -f docker-compose.sqlite.yml down
```

For a non-demo setup, use a separate database. See [SQLite and PostgreSQL deployment](docs/operations.md#database-choice) or the [native demo guide](docs/operations.md#isolated-demo).

## Launch networks and assets

| Network | Receiving assets |
| --- | --- |
| TRON Mainnet | USDT (TRC-20), TRX |
| TRON Nile testnet | USDT (TRC-20), TRX |
| Base Mainnet | USDC and Bridged USDT (ERC-20) |

Import a pool of receiving addresses for each network you enable. Each payment reserves one address permanently.

Choose TRON mainnet or Nile per deployment. Configure the [TRON](docs/operations.md#tron-usdt-and-trx) or [Base](docs/operations.md#base-usdc-and-bridged-usdt) RPC before accepting live payments.

## Create a checkout session

Set `CRABPAY_API_KEY` on your server to a merchant key with `payments:write`. This example prices one item at **10.00 USDC**. Checkout prices use integer minor units. The buyer chooses from the receiving assets available for that order.

```bash
curl -fsS http://localhost:8080/v1/checkout/sessions \
  -H "Authorization: Bearer ${CRABPAY_API_KEY:?Set CRABPAY_API_KEY}" \
  -H 'Content-Type: application/json' \
  -H 'Idempotency-Key: order-1001' \
  -d '{
    "mode": "payment",
    "line_items": [{
      "quantity": 1,
      "price_data": {
        "currency": "usdc",
        "unit_amount": 1000,
        "product_data": {"name": "Coffee beans"}
      }
    }],
    "success_url": "https://example.com/paid"
  }'
```

Redirect the buyer to the returned `url`. Reuse the idempotency key for retries of this order and choose a new key for each new order. Before fulfillment, verify the [webhook signature](docs/api.md#webhooks) and process each `checkout.session.completed` event ID once. A browser redirect alone cannot establish payment.

## Hosted checkout

Price a Checkout Session in USDC or a [supported fiat currency](docs/api.md#stripe-style-checkout). Buyers can pay from a wallet or exchange without connecting a wallet to CrabPay.

1. **Choose a network and token.** Confirming locks the network, token, exchange rate and receiving address for this session.
2. **Send the exact amount.** Scan the QR code for the address or copy it. Enter the amount separately and check that the recipient will receive the full amount after withdrawal fees.
3. **Wait for confirmation.** The page updates automatically. If a transfer does not appear, buyers can submit its transaction ID (TxID) for verification.

The worker verifies finalized transfers and queues signed webhooks with retries. Late or mismatched payments go to merchant review.

In **Settings → Checkout appearance**, customize the merchant name, logo, button color, payment instructions and support links. You can also disable the five-second automatic return to your site after successful payment. Buyers can switch between six languages and light or dark mode.

## Merchant dashboard

| Task | Where to start |
| --- | --- |
| Reconcile receipts | **Overview** groups mainnet receipts by asset in UTC. USDT includes Base Bridged USDT. Expand **Network breakdown** for individual networks. Nile is separate. The network filter affects receipts only. |
| Review orders | **Orders** shows payment details and linked transfers. Filters also apply to CSV exports. Orders and Overview refresh every 15 seconds while visible. |
| Price in local currency | **Settings → Exchange rates** supports USDC and 78 fiat currencies. Enable a currency, then set a fixed rate or use automatic quotes. Outside demo mode, set `COINGECKO_DEMO_API_KEY` on the worker for automatic rates. |
| Troubleshoot missing options | In **Settings → Payment methods**, check the currency, scanner, unused addresses and rates. Automatic quotes refresh every minute and expire after ten minutes. |
| Change preferences | Open the sidebar account menu for six languages and System, Light or Dark themes. Preferences stay in this browser. Use **Settings → General** for password and session controls. |

## Before going live

Keep the development Compose services on loopback. Configure HTTPS, production credentials and a public base URL. Close registration after onboarding. Run **one worker per database** and test backup recovery and signed webhook delivery. Review the [release checklist](docs/release/README.md) for outstanding validation.

## Documentation

- [HTTP API and webhooks](docs/api.md)
- [Architecture](docs/architecture.md)
- [Payment lifecycle](docs/payment-lifecycle.md)
- [Database and backups](docs/database.md)
- [Security](docs/security.md)
- [Development checks](docs/operations.md#tests)
- [Release validation](docs/operations.md#release-validation)

## Legal Disclaimer

CrabPay is software provided for general-purpose development and self-hosted deployment.

The maintainers do not operate a payment service, custody user funds, or process payments on behalf of merchants.

Users are responsible for ensuring compliance with applicable laws and regulations in their jurisdictions.

The software must not be used for unlawful activities.
