import assert from "node:assert/strict";
import {test} from "node:test";
import {createRequire} from "node:module";
import {readFileSync} from "node:fs";
import {createElement} from "react";
import {renderToStaticMarkup} from "react-dom/server";
import ts from "typescript";

// Load the dashboard components in this isolated Node test without a dev server.
const require = createRequire(import.meta.url);
for (const suffix of [".ts", ".tsx"]) {
  require.extensions[suffix] = (mod, fileName) => {
    const {outputText} = ts.transpileModule(readFileSync(fileName, "utf8"), {
      fileName, compilerOptions: {module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022, jsx: ts.JsxEmit.ReactJSX},
    });
    mod._compile(outputText, fileName);
  };
}
const {OrderTable} = require("../src/pages/Orders.tsx");
const {Status} = require("../src/components.tsx");
const {messages} = require("../src/messages.ts");

test("compact and full orders preserve the accessible reference and actual amount", () => {
  const reference = "SHOP-2026-12-13-0123456789";
  const order = {id:"csess_1", reference, status:"SUCCEEDED", currency:"cny", minor_units:2,
    amount_total:10000, amount_base_units:"14970060", received_base_units:"14970061",
    network:"base", asset:"USDC", created_at:"2026-12-13T12:00:00Z",tx_hash:"hidden-in-detail"};
  for (const compact of [true, false]) {
    const html = renderToStaticMarkup(createElement(OrderTable, {compact,orders:[order]}));
    assert.equal(html.match(/<td /g).length, compact ? 5 : 7);
    assert(html.includes('aria-label="' + reference + '"'));
    assert(html.includes("14.970061"));
    assert.equal(html.includes("14.97006 "), !compact);
    assert(!html.includes("hidden-in-detail"));
  }
});

test("neutral, pending, paid, review and failed states have distinct styles", () => {
  const kind = value => renderToStaticMarkup(createElement(Status,{value})).match(/class="([^"]+)"/)[1].trim();
  assert.equal(kind("OPEN"),kind("EXPIRED"));
  assert.equal(kind("EXPIRED"),kind("CLOSED"));
  assert.equal(kind("PENDING"),kind("CONFIRMING"));
  assert.equal(new Set(["OPEN","PENDING","SUCCEEDED","REVIEW_REQUIRED","failed"].map(kind)).size,5);
});

test("all dashboard translations preserve placeholders", () => {
  const tokens = text => (text.match(/\{\w+\}/g) ?? []).sort();
  for (const [source,translations] of Object.entries(messages)) {
    assert.equal(translations.length,5,source);
    for (const text of translations) {
      assert(text.trim(), source);
      assert.deepEqual(tokens(text), tokens(source), source);
    }
  }
});

test("receipt cards precede order metrics and focus the chart without hiding other totals", context => {
  const {Overview} = require("../src/pages/Overview.tsx");
  const components = require("../src/components.tsx");
  const react = require("react");
  const day = "2026-12-13";
  const trend = {from:"2026-12-12",to:day,today:day,orders:{total:2,paid:2,pending:0,expired:0,average_seconds:60},
    data:["USDT","USDC"].map((asset,i) => ({day,asset,network:"base",amount_base_units:String((i+1)*1000000),count:1}))};
  const mockData = context.mock.method(components, "useResource");
  for (const selected of ["", "USDC"]) {
    const replies = [{data:[]},trend,[{data:[]},{data:[]}],undefined,undefined];
    mockData.mock.mockImplementation(() => ({data:replies.shift()}));
    const original = react.useState;
    let assetNext = false;
    const state = context.mock.method(react,"useState",value => {
      const initial = assetNext ? selected : value;
      assetNext = value === "mainnets";
      return original(initial);
    });
    const html = renderToStaticMarkup(createElement(Overview,{demo:true}));
    state.mock.restore();
    assert(html.indexOf('class="receipt-assets"') < html.indexOf('class="order-metrics"'));
    assert(html.includes("<b>1</b>") && html.includes("<b>2</b>"));
    assert.equal(html.match(/<polyline /g).length, selected ? 1 : 2);
    assert.equal(html.includes('class="trend-selector"'),false);
    assert(!html.includes("TRON Nile"));
  }
});

test("direct payments have the same order total in both tables", () => {
  const order = {id:"pay_direct",status:"PENDING",currency:null,minor_units:null,amount_total:null,
    asset:"USDC",network:"base",amount_base_units:"1234567",received_base_units:null,created_at:"2026-12-13T12:00:00Z"};
  for (const compact of [true,false]) {
    const html = renderToStaticMarkup(createElement(OrderTable,{compact,orders:[order]}));
    const total = html.split("<td ")[2].split("</td>")[0];
    assert(total.includes("1.234567") && total.includes("USDC"));
  }
});

test("review, inventory and quote warnings share one actionable panel", context => {
  const {Overview} = require("../src/pages/Overview.tsx");
  const components = require("../src/components.tsx");
  const health = [{data:[{network:"base",configured:true,ready:true}]},{data:[{network:"base",available:1}]}];
  const trend = {needs_review:1,from:"2026-12-12",to:"2026-12-13",today:"2026-12-13",
    orders:{total:1,paid:0,expired:0,pending:1,average_seconds:null},data:[]};
  const rates = {receiving:{"base/USDC":true},data:[{enabled:true,currency:"cny",network:"base",asset:"USDC",mode:"automatic",as_of:null}]};
  const replies = [{data:[]},trend,health,undefined,rates];
  context.mock.method(components,"useResource",() => ({data:replies.shift()}));
  const html = renderToStaticMarkup(createElement(Overview,{demo:true}));
  assert.equal(html.match(/class="attention-list"/g).length,1);
  for (const link of ["orders?status=REVIEW_REQUIRED","addresses","settings?section=rates"]) {
    assert(html.includes("/dashboard/" + link));
  }
});
