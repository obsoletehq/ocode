import { Check, Copy, X } from "lucide-react";
import { useEffect, useState } from "react";
import { useT } from "../i18n/core";
import { IconButton } from "../ui";
import { copyText } from "./safe";

export function CopyButton({ text, label, className }: { text: string | (() => string); label: string; className?: string }) {
  const t = useT();
  const [state, setState] = useState<"idle" | "copied" | "failed">("idle");
  useEffect(() => {
    if (state === "idle") return;
    const timer = setTimeout(() => setState("idle"), 2000);
    return () => clearTimeout(timer);
  }, [state]);
  const Icon = state === "copied" ? Check : state === "failed" ? X : Copy;
  return (
    <>
      <IconButton
        label={label}
        className={className}
        onClick={() => {
          void copyText(typeof text === "function" ? text() : text).then((ok) => setState(ok ? "copied" : "failed"));
        }}
      >
        <Icon size={14} strokeWidth={1.75} aria-hidden="true" />
      </IconButton>
      <span className="sr" role="status">
        {state === "copied" ? t("code.copied") : state === "failed" ? t("code.copyFailed") : ""}
      </span>
    </>
  );
}
