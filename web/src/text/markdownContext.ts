import { createContext } from "react";

export const MarkdownContext = createContext<{
  /** What inline code may say, and the changed file it names. */
  files: ReadonlyMap<string, string>;
  onOpenFile(path: string): void;
}>({ files: new Map(), onOpenFile() {} });
