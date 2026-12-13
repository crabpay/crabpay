"""Build the standalone checkout demo from the production template with offline data."""
from pathlib import Path

root = Path(__file__).resolve().parents[1]
source = root / "src/api/checkout"
html = (source / "page.html").read_text()
html = html.replace("__STYLE__", (source / "style.css").read_text())
html = html.replace("__LANGUAGE__", (source / "language.js").read_text())
html = html.replace("__DEMO_NOTICE__", '<p class="demo-note" data-zh="演示订单，所有转账均为模拟，请勿支付真实资金。">Demo checkout · Do not send real funds.</p>')
html = html.replace('<link rel="stylesheet" href="/assets/fonts/be-vietnam-pro.css">', "")
html = html.replace(' nonce="__NONCE__"', "")
html = html.replace('<script src="/assets/checkout/qrcodegen.js"></script>',
                    "<script>" + (source / "vendor/qrcodegen.js").read_text() + "</script>")
html = html.replace("</main>", """</main>
<dialog id="demo-link" style="border:1px solid var(--line);border-radius:14px;padding:24px">
  <strong></strong>
  <p data-zh="演示订单，所有转账均为模拟，请勿支付真实资金。">Offline preview · No external link</p>
  <form method="dialog"><button style="margin-top:14px;background:#265c51;color:white">OK</button></form>
</dialog>""")
mock = """
  const sample = {
    demo: true, merchant_name: "Northwind Studio", order_id: "DEMO-001",
    branding: {brand_color: "#265c51", support_url:"#support", terms_url:"#terms", privacy_url:"#privacy"}, amount_total: 12900, currency: "usd", minor_units: 2,
    items: [{quantity:1,description:"Studio headphones",amount_total:9900},
            {quantity:1,description:"Travel case",amount_total:3000}],
    created:Math.floor(Date.now()/1000), status:"open", settlement_status:null, expires_at:Math.floor(Date.now()/1000)+900,
    receiving_options:[{asset:"USDT",network:"tron-mainnet"},{asset:"USDC",network:"base"},{asset:"USDT",network:"base"}]
  };
  // Offline links illustrate placement without navigating to a merchant site.
  for (const id of ["support_url", "terms_url", "privacy_url"]) {
    node(id).onclick = event => {
      event.preventDefault();
      const dialog = node("demo-link");
      dialog.querySelector("strong").textContent = node(id).textContent.trim();
      dialog.showModal();
    };
  }
  const scene = location.hash.slice(1);
  if (scene) {
    sample.quote = {asset:"USDC",network:"base",rate:"1",amount:"129.000000",address:"BASE-DEMO-ONLY-NOT-A-WALLET-ADDRESS"};
    sample.settlement_status = ({paid:"SUCCEEDED", confirming:"CONFIRMING", review:"REVIEW_REQUIRED",
      expired:"EXPIRED", closed:"CLOSED"})[scene] || "PENDING";
    if (scene === "expired") sample.status = "expired";
    if (scene === "paid") {
      sample.status = "complete";
      sample.payment_status = "paid";
    }
    if (scene === "paid" || scene === "review") {
      sample.receipt = {amount:scene === "paid" ? "129.000000" : "128.500000", tx_hash:"DEMO-TX-001"};
    }
  }
  window.addEventListener("hashchange", () => location.reload());
  async function request(path, options) {
    if (path === "/select") {
      const choice = JSON.parse(options.body);
      sample.quote = {...choice,rate:"1",amount:"129.000000",address:choice.network==="tron-mainnet"?"TRON-DEMO-ONLY-NOT-A-WALLET-ADDRESS":"BASE-DEMO-ONLY-NOT-A-WALLET-ADDRESS"};
    }
    return {...sample, server_time:Math.floor(Date.now()/1000), syncedAt:performance.now()};
  }
"""
html = html[:html.index("  async function request")] + mock + html[html.index("  function renderQr"):]
(root / "Checkout-preview.html").write_text(html)
