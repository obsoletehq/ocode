/** Placeholder: track D replaces this file. It draws the tabs, the close button and an empty body. */
import { X } from "lucide-react";
import type { PanelProps } from "../contract/components";
import type { PanelTab } from "../contract/store";
import { useT } from "../store/hooks";
import { IconButton, Tabs } from "../ui";
import css from "./placeholder.module.css";

const TABS: PanelTab[] = ["changes", "context", "checkpoints", "todos"];

export function Panel({ tab, onTab, onClose, layout }: PanelProps) {
  const t = useT();
  return (
    <div className={css.panel}>
      <Tabs
        label={t("region.panel")}
        listClassName={css.head}
        tabs={TABS.map((value) => ({ value, label: t(`tabs.${value}`) }))}
        value={tab}
        onChange={onTab}
      >
        <div className={css.body}>{tab === "todos" ? t("todos.empty") : t(`tabs.${tab}`)}</div>
      </Tabs>
      {layout !== "side" && (
        <IconButton className={css.close} label={t("panel.close")} onClick={onClose}>
          <X size={16} strokeWidth={1.75} aria-hidden="true" />
        </IconButton>
      )}
    </div>
  );
}
