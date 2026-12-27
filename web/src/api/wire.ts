/** Reading what the server sends. */

/**
 * The mode `safe` is now called `approve`; an older server or a stored session may still say `safe`.
 * Only the places that carry a mode are rewritten, never a tool's input.
 */
function renameMode(this: Record<string, unknown>, key: string, value: unknown): unknown {
  if (value === "safe" && key === "policy.mode") return "approve";
  const carriesMode = "cwd" in this || this.type === "mode.changed" || "auto_compact" in this;
  if (value === "safe" && key === "mode" && carriesMode) return "approve";
  if (key === "modes" && Array.isArray(value)) return value.map((mode) => (mode === "safe" ? "approve" : mode));
  return value;
}

export const parseWire = (text: string): unknown => JSON.parse(text, renameMode);
