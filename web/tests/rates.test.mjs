import {test} from "node:test";
import assert from "node:assert/strict";
import {currencyChoices, decimalPrice, fixedRate, paymentPairs, quoteState, visibleQuotes} from "../src/rates.ts";

test("currency per token round-trips to integer tokens per currency", () => {
  assert.deepEqual(fixedRate("6.6800"), {rate_num: "25", rate_den: "167"});
  assert.deepEqual(decimalPrice("25","167"), {text:"6.68", exact:true});
  assert.deepEqual(decimalPrice("3","1"), {text:"0.333333333333333333", exact:false});
  for (const text of ["1","0.000000000000000001","9223372036854775807","100.01"]) {
    const rate = fixedRate(text);
    assert.equal(decimalPrice(rate.rate_num, rate.rate_den).text, text);
  }
  for (const text of ["0", "-1", "1e5", "Infinity", "0.0000000000000000001", "9223372036854775808"]) {
    assert.equal(fixedRate(text), null);
  }
});

test("market freshness matches the ten-minute selection window", () => {
  const checked = "2026-12-13T01:00:00Z";
  assert.equal(quoteState(null,checked), "No quote");
  assert.equal(quoteState("2026-12-13T00:50:00Z",checked), "Ready");
  assert.equal(quoteState("2026-12-13T00:49:59Z",checked), "Expired");
  assert.equal(quoteState("2026-12-13T01:00:01Z",checked), "Expired");
});

test("demo quotes only include enabled simulated pairs", () => {
  const all = paymentPairs(false).map(([id]) => id);
  const data = all.map(id => {
    const [network,asset] = id.split("/");
    return {network,asset,enabled:true};
  });
  const receiving = Object.fromEntries(all.map(id => [id,true]));
  assert.equal(visibleQuotes({data,receiving},true).length,3);
  receiving["base/USDT"] = false;
  data.find(row => row.asset === "USDC").enabled = false;
  assert.deepEqual(visibleQuotes({data,receiving},true),[{network:"tron-mainnet",asset:"USDT",enabled:true}]);
});

test("currency search keeps enabled fiat first and excludes USDC from editable options", () => {
  const codes = ["cny", "usd", "sgd", "usdc"];
  const search = (query, locale = "en") => currencyChoices(codes, new Set(["usd"]), query, locale).map(row => row.code);
  assert.deepEqual(search(""), ["usd", "cny", "sgd"]);
  assert.deepEqual(search(" CnY "), ["cny"]);
  assert.deepEqual(search("人民币", "zh-CN"), ["cny"]);
  assert.deepEqual(search("Singapore"), ["sgd"]);
  assert.deepEqual(search("unknown"), []);
});

test("merged rate editing scopes a price to matching enabled networks only", async () => {
  const {groupedQuotes} = await import("../src/rates.ts");
  const base = {enabled:true, currency:"cny", asset:"USDT", network:"base", mode:"fixed", rate_num:"25", rate_den:"167"};
  const tron = {...base, network:"tron-mainnet"};
  const rates = {receiving:{"base/USDT":true,"tron-mainnet/USDT":true},data:[base,tron]};
  const groups = () => [...groupedQuotes(rates,true).values()].map(group => group.networks);
  assert.deepEqual(groups(),[["base","tron-mainnet"]]);
  tron.rate_den = "168";
  assert.deepEqual(groups(),[["base"],["tron-mainnet"]]);
  rates.receiving["base/USDT"] = false;
  assert.deepEqual(groups(),[["tron-mainnet"]]);
});
