// Component CSS uses tokens only: no raw colour, radius, duration or z-index.
import { readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const source = join(dirname(fileURLToPath(import.meta.url)), "../src");
const rules = [
  ["raw colour", /#[0-9a-f]{3,8}\b|\b(?:rgb|rgba|hsl|hsla|oklch)\(/i],
  ["raw radius", /border(?:-[a-z]+)*-radius\s*:(?![^;]*(?:var\(|\b0\b|50%|inherit))[^;]+/],
  ["raw duration", /(?:transition|animation)(?:-duration|-delay)?\s*:[^;]*\b[1-9]\d*(?:\.\d+)?m?s\b/],
  ["raw z-index", /z-index\s*:\s*-?[2-9]|z-index\s*:\s*\d{2,}/],
];
const errors = [];
for (const file of readdirSync(source, { recursive: true }).map(String)) {
  if (!file.endsWith(".css") || file.endsWith("tokens.css") || file.endsWith("fonts.css")) continue;
  readFileSync(join(source, file), "utf8")
    .split("\n")
    .forEach((line, index) => {
      for (const [name, pattern] of rules) {
        // Masks are alpha channels, not colours.
        if (name === "raw colour" && line.includes("mask")) continue;
        if (pattern.test(line)) errors.push(`src/${file}:${index + 1}: ${name}: ${line.trim()}`);
      }
    });
}
if (errors.length) {
  console.error(errors.join("\n"));
  process.exit(1);
}
