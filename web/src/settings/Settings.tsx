/** Placeholder: track D replaces this file. */
import type { SettingsProps } from "../contract/components";
import { useT } from "../store/hooks";
import css from "./placeholder.module.css";

export function Settings({ section }: SettingsProps) {
  const t = useT();
  return (
    <div className={css.page}>
      <h2>{t("settings.title")}</h2>
      <p>{section}</p>
    </div>
  );
}
