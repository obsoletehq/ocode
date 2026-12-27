import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { TooltipProvider } from "../ui";
import { CodeBlock } from "./CodeBlock";
import { highlight } from "./highlight";
import { rows } from "./LongText";
import { safeUrl, visibleText } from "./safe";

const show = (code: string, language?: string) =>
  render(
    <TooltipProvider>
      <CodeBlock code={code} language={language} label="Sample" />
    </TooltipProvider>,
  );
const lines = (n: number) => Array.from({ length: n }, (_, at) => `line ${at + 1}`).join("\n");

describe("untrusted text", () => {
  it("writes out controls and bidirectional marks, and keeps emoji joiners", () => {
    expect(visibleText("a\u202eb\u0007\u200bc\r\n")).toBe("aU+202EbU+0007U+200Bc\n");
    expect(visibleText("👩\u200d💻\tx")).toBe("👩\u200d💻\tx");
  });

  it("links only http, https and mailto", () => {
    expect(safeUrl("https://example.com/a")?.host).toBe("example.com");
    for (const bad of ["javascript:alert(1)", " JaVaScRiPt:alert(1)", "data:text/html,x", "/relative", "file:///etc", 4])
      expect(safeUrl(bad)).toBeNull();
  });
});

describe("CodeBlock", () => {
  it("highlights known languages as elements and keeps markup inert", async () => {
    const { container } = show('const a = "<img src=x onerror=alert(1)>";', "ts");
    await waitFor(() => expect(container.querySelector(".hljs-keyword")).not.toBeNull());
    expect(container.querySelector("img")).toBeNull();
    expect(screen.getByRole("region", { name: "Sample" }).textContent).toContain("<img src=x");
  });

  it("folds over 24 lines and opens in place", () => {
    show(lines(30));
    const region = screen.getByRole("region");
    expect(region.textContent).not.toContain("line 25");
    fireEvent.click(screen.getByRole("button", { name: "Show all 30 lines" }));
    expect(region.textContent).toContain("line 30");
  });

  it("keeps very long output out of the page and opens it in a virtual list", () => {
    const { baseElement } = show(lines(50_000));
    expect(baseElement.textContent!.length).toBeLessThan(2000);
    fireEvent.click(screen.getByRole("button", { name: "Show all 50,000 lines" }));
    expect(screen.getByRole("dialog")).toBeTruthy();
    expect(baseElement.textContent!.length).toBeLessThan(5000);
  });

  it("splits enormous single lines without losing text", () => {
    expect(rows("x".repeat(5000)).join("")).toHaveLength(5000);
  });

  it("copies the original text", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    show("echo hi\n");
    fireEvent.click(screen.getByRole("button", { name: "Copy code" }));
    await waitFor(() => expect(screen.getByText("Copied")).toBeTruthy());
    expect(writeText).toHaveBeenCalledWith("echo hi\n");
  });

  it("does not highlight what is too long or unknown", async () => {
    expect(await highlight(lines(6000), "ts")).toBeNull();
    expect(await highlight("x", "no-such-language")).toBeNull();
    expect(await highlight("fn main() {}", "rust")).not.toBeNull();
  });
});
