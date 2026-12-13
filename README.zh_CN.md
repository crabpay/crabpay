# CrabPay

**自托管加密货币收款网关，支持 TRON 和 Base**

[English](README.md) · 简体中文 · [快速体验](#快速体验) · [商户接入](#通过-api-创建收银台)

商户可以在后台创建付款链接，也可以通过 API 将买家引导到收银台。买家直接向商户控制的地址转账，CrabPay 负责核验链上到账情况，并通过带签名的 Webhook 通知商户系统。私钥始终由商户保管。

**v0.1.0 预发布版** · [更新记录](CHANGELOG.md)

## 快速体验

**只看收银台**　在源码根目录运行 `python3 scripts/build-checkout-preview.py`，用浏览器打开生成的 `Checkout-preview.html` 即可离线预览。在文件地址末尾加上 `#pending`、`#confirming`、`#paid`、`#review`、`#expired` 或 `#closed`，可以预览不同的支付状态。

**模拟一笔收款**　在源码根目录运行以下命令。Docker Compose 会启动 API 和一个 Worker，使用独立的 SQLite 数据卷。Demo 模拟链上转账，自动汇率会请求 CoinGecko 实时行情。**请勿向预览或 Demo 地址转入真实资金。**

```bash
APP_ENV=demo TRON_HTTP_URL= BASE_RPC_URL= BOOTSTRAP_API_KEY= \
  docker compose -p crabpay-demo -f docker-compose.sqlite.yml up -d --build --wait
```

1. 打开[商户后台](http://localhost:8080/dashboard)，注册账号。
2. 在「订单」中创建付款链接，打开链接，在收银台确认网络和币种。
3. 回到订单详情，模拟一笔足额转账，观察收银台自动更新。再创建一笔订单，模拟少付，查看待审核流程。

用以下命令停止 Demo 并保留数据。

```bash
docker compose -p crabpay-demo -f docker-compose.sqlite.yml down
```

真实收款须使用独立数据库。

## 支持的网络和币种

| 网络 | 收款币种 |
| --- | --- |
| TRON 主网 | USDT（TRC-20）、TRX |
| TRON Nile 测试网 | USDT（TRC-20）、TRX |
| Base 主网 | USDC、Bridged USDT（ERC-20） |

每个部署选择一个 TRON 网络。真实收款前，配置 TRON 或 Base RPC，并按网络导入公开收款地址。**每笔支付独占一个地址，订单过期后地址也不会回到可用池。**

## 通过 API 创建收银台

在服务端将拥有 `payments:write` 权限的商户密钥设置为环境变量 `CRABPAY_API_KEY`。示例商品定价为 **10.00 USDC**，金额使用计价币种的最小计价单位填写。买家可从该订单可用的网络和币种中选择付款方式。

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

将买家引导至响应中的 `url`。同一笔订单重试时复用原来的 `Idempotency-Key`，新订单使用新值。发货前务必验证 Webhook 签名，并按事件 ID 对 `checkout.session.completed` 去重。仅凭浏览器跳回成功页无法确认到账。

## 收银台

1. **选择付款方式**。确认后，本次支付的网络、币种、汇率和地址即锁定。如需更换，请使用新订单。
2. **足额转账**。买家可以用钱包或交易所转账，无需连接钱包。二维码只包含收款地址，需单独填写金额，并确保扣除提现手续费后足额到账。
3. **等待确认**。页面自动更新。真实转账未显示时，买家可提交交易哈希（TxID）供系统核验。迟到或金额不符的转账进入人工审核。

在「设置 → 收银台外观」中可配置商户名称、Logo、按钮颜色、付款说明和客服链接，也可关闭支付成功后五秒自动返回商户网站的功能。

## 商户后台

| 场景 | 操作 |
| --- | --- |
| 查看收款 | 概览按 UTC 统计，主网按币种汇总。USDT 包含 Base Bridged USDT，USDC 单独显示。展开网络明细可查看各链金额，Nile 测试网单列。网络筛选只影响收款统计。 |
| 订单对账 | 订单详情展示关联转账，CSV 导出沿用筛选条件。概览和订单页在可见时每 15 秒刷新。 |
| 用人民币标价 | 支持 USDC 和 78 种法币。在「设置 → 汇率」中启用 CNY，选择固定汇率或自动报价。非 Demo 环境使用自动报价时，需为 Worker 配置 `COINGECKO_DEMO_API_KEY`。 |
| 排查无可用收款方式 | 在「设置 → 收款方式」中选择计价币种，检查网络扫描状态、可用地址和汇率。自动报价每分钟刷新，十分钟后过期。 |
| 切换语言和主题 | 侧栏底部的账户菜单支持简体中文、繁体中文、英语、日语、韩语和俄语，以及跟随系统、浅色和深色主题。偏好保存在当前浏览器。 |

## 上线前

开发用 Compose 服务仅限本机访问。生产环境需配置 HTTPS、独立凭据和对外访问地址，完成开户后关闭注册。每个数据库只运行一个 Worker。上线前演练数据恢复和签名回调。

## 免责声明

CrabPay 是供开发和自托管部署使用的软件。维护者不运营支付服务，不托管用户资金，也不代商户处理付款。使用者须遵守所在司法辖区的适用法律法规，禁止将本软件用于非法活动。
