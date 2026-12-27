// The production build must run under the server's content security policy and stay within budget.
import { readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { gzipSync } from "node:zlib";

const assets = join(dirname(fileURLToPath(import.meta.url)), "../../crates/ocode-server/assets");
const html = readFileSync(join(assets, "index.html"), "utf8");
const errors = [];

for (const [, attributes, body] of html.matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script>/g)) {
  if (!/\bsrc=/.test(attributes) || body.trim()) errors.push("index.html has an inline script");
}
if (/\son[a-z]+=|<style\b|\sstyle=/i.test(html)) errors.push("index.html has inline handlers or styles");
if (/(?:src|href)="(?:https?:)?\/\//.test(html)) errors.push("index.html loads from another host");

const files = readdirSync(assets, { recursive: true })
  .map(String)
  .filter((file) => statSync(join(assets, file)).isFile());
const total = files.reduce((sum, file) => sum + statSync(join(assets, file)).size, 0);
const initial = [...html.matchAll(/(?:src|href)="\/(assets\/[^"]+\.(?:js|css))"/g)].map((match) => match[1]);
const compressed = (suffix) =>
  initial
    .filter((file) => file.endsWith(suffix))
    .reduce((sum, file) => sum + gzipSync(readFileSync(join(assets, file))).length, 0);

const budgets = [
  ["initial JS, gzip", compressed(".js"), 180 * 1024],
  ["initial CSS, gzip", compressed(".css"), 25 * 1024],
  ["all assets", total, 3 * 1024 * 1024],
];
for (const [name, size, limit] of budgets) {
  console.log(`${name}: ${(size / 1024).toFixed(1)} KB of ${limit / 1024} KB`);
  if (size > limit) errors.push(`${name} is over budget`);
}
if (errors.length) {
  console.error(errors.join("\n"));
  process.exit(1);
}
