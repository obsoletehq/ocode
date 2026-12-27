import { render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { TooltipProvider } from "../ui";
import { splitBlocks } from "./blocks";
import { Markdown } from "./Markdown";
import { MarkdownContext } from "./markdownContext";

const parsed = vi.hoisted(() => [] as string[]);
vi.mock("react-markdown", async (original) => {
  const real = await original<typeof import("react-markdown")>();
  const Real = real.default;
  return {
    ...real,
    default: (props: Parameters<typeof Real>[0]) => {
      parsed.push(props.children ?? "");
      return <Real {...props} />;
    },
  };
});

const view = (text: string) => (
  <TooltipProvider>
    <Markdown text={text} />
  </TooltipProvider>
);

describe("splitBlocks", () => {
  it("cuts at blank lines but keeps fences and lists whole", () => {
    expect(splitBlocks("a\n\nb").map((block) => block.text)).toEqual(["a", "b"]);
    expect(splitBlocks("- a\n\n- b\n\n  more\n\nc")).toHaveLength(2);
    expect(splitBlocks("```\nx\n\ny\n```\n\nz")).toHaveLength(2);
  });

  it("marks an unfinished fence", () => {
    expect(splitBlocks("t\n\n```ts\nconst a").at(-1)).toEqual({ text: "```ts\nconst a", open: true });
    expect(splitBlocks("```ts\na\n```").at(-1)?.open).toBe(false);
  });
});

describe("Markdown", () => {
  it("re-parses only the last block when text is appended", async () => {
    const { rerender, container } = render(view("First paragraph.\n\nSecond"));
    // The fallback is the only paragraph with a class: wait for the parsed ones to be committed.
    await waitFor(() => expect(container.querySelector("p[class]")).toBeNull());
    parsed.length = 0;
    rerender(view("First paragraph.\n\nSecond grows"));
    await waitFor(() => expect(parsed).toEqual(["Second grows"]));
  });

  it("shows an unfinished fence as code from its first line", async () => {
    render(view("```\nnpm te"));
    await waitFor(() => expect(screen.getByRole("region").textContent).toBe("npm te"));
  });

  it("runs, loads and requests nothing from hostile text", async () => {
    const { container } = render(
      view(
        [
          "<script>alert(1)</script> <img src=x onerror=alert(1)>",
          "[bad](javascript:alert(1)) [data](data:text/html,x) [good](https://example.com/p)",
          "![remote](https://evil.test/leak.png) ![inline](data:image/png;base64,AA)",
          "A &#x202E; mark",
        ].join("\n\n"),
      ),
    );
    await screen.findByText("good");
    expect(container.querySelectorAll("script, img, iframe")).toHaveLength(0);
    const links = [...container.querySelectorAll("a")];
    expect(links.map((link) => link.getAttribute("href"))).toEqual(["https://example.com/p", "https://evil.test/leak.png"]);
    expect(links[0]).toHaveProperty("rel", "noopener noreferrer");
    expect(links[0]?.title).toBe("example.com");
    expect(screen.getByText("Image: inline")).toBeTruthy();
    expect(container.textContent).toContain("U+202E");
  });

  it("turns the name of a changed file into a button", async () => {
    const open = vi.fn();
    render(
      <MarkdownContext.Provider value={{ files: new Map([["deliver.ts", "src/deliver.ts"]]), onOpenFile: open }}>
        {view("See `deliver.ts` and `other.ts`.")}
      </MarkdownContext.Provider>,
    );
    (await screen.findByRole("button", { name: "deliver.ts" })).click();
    expect(open).toHaveBeenCalledWith("src/deliver.ts");
    expect(screen.queryByRole("button", { name: "other.ts" })).toBeNull();
  });
});
