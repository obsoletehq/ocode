/** Grammars and the highlighter. Loaded on demand: by the page for short code, by the worker for long. */
import type { Root } from "hast";
import { common, createLowlight } from "lowlight";

const lowlight = createLowlight(common);
lowlight.registerAlias({ xml: ["vue", "svelte"], ini: ["toml"], bash: ["zsh", "fish"], diff: ["patch"] });

export function run(code: string, language: string): Root | null {
  return lowlight.registered(language) ? lowlight.highlight(language, code) : null;
}
