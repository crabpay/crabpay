import {test} from "node:test";
import assert from "node:assert/strict";
import {receiptSeries, previousPeriod, changePercent} from "../src/receipts.ts";

const today = "2026-01-02";
function bucket(network, asset, amount, day = today, count = 1) {
  return {network, asset, day, count, amount_base_units: amount};
}

const data = [
  bucket("tron-mainnet", "USDT", "9007199254740993123456", today, 4),
  bucket("base", "USDC", "11234567", today, 2),
  bucket("base", "USDT", "25000000"),
  bucket("tron-nile", "USDT", "3000000"),
  bucket("tron-mainnet", "TRX", "42000000"),
  bucket("tron-mainnet", "USDT", "1", "2025-12-31"),
];

test("same-day mainnet USDT sums exactly across chains, with a reconciled split", () => {
  const groups = receiptSeries(data, today, 7);
  assert.deepEqual(groups, receiptSeries([...data].reverse(), today, 7));
  assert.deepEqual(groups.map(row => row.asset), ["USDT", "USDC", "TRX"]);
  const [usdt,usdc,trx] = groups;
  assert.equal(usdt.total, 9007199254741018123457n);
  assert.equal(usdt.count, 6);
  assert.deepEqual(usdt.rows.at(-1), {day: today, count: 5, amount: 9007199254741018123456n});
  assert.deepEqual(usdt.rows.at(-2), {day: "2026-01-01", amount: 0n, count: 0});
  assert.deepEqual(usdt.split, [
    {network:"base", amount:25000000n, count:1},
    {network:"tron-mainnet", amount:9007199254740993123457n, count:5},
  ]);
  assert.equal(usdc.total,11234567n);
  assert.equal(trx.total,42000000n);
});

test("individual networks are selectable and Nile is opt-in", () => {
  assert.deepEqual(receiptSeries(data,today,7,"base").map(g=>g.total), [25000000n,11234567n]);
  assert.deepEqual(receiptSeries(data,today,7,"tron-nile").map(g=>g.total), [3000000n]);
  assert.deepEqual(receiptSeries([data[3]],today,7), []);
  assert.deepEqual(receiptSeries([],today,7), []);
});

test("period boundaries and zero-filled days", () => {
  const old = [bucket("base", "USDC", "1000000", "2025-12-04")];
  assert.deepEqual(receiptSeries(old,today,7), []);
  const [month] = receiptSeries(old,today,30);
  assert.equal(month.rows.length,30);
  assert.equal(month.rows[0].amount,1000000n);
  assert.equal(month.total,1000000n);
  assert.equal(month.rows.at(-1).amount,0n);
  assert.deepEqual(previousPeriod("2025-12-27",today),{from:"2025-12-20",to:"2025-12-26"});
  assert.deepEqual(previousPeriod("2024-03-01","2024-03-01"),{from:"2024-02-29",to:"2024-02-29"});
});

test("percentage change handles a zero baseline, decreases and large totals", () => {
  assert.equal(changePercent(1n,0n),null);
  assert.equal(changePercent(1n,3n),"−66.7%");
  assert.equal(changePercent(9n**30n*9n,9n**30n*8n),"+12.5%");
  assert.equal(changePercent(1n,1n),"0.0%");
});
