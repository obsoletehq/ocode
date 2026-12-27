import { run } from "./highlightCore";

self.onmessage = (event: MessageEvent<{ id: number; code: string; language: string }>) => {
  const { id, code, language } = event.data;
  self.postMessage({ id, tree: run(code, language) });
};
