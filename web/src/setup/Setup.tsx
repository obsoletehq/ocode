/** Placeholder: track D replaces this file. */
import { useT } from "../store/hooks";
import { Mark } from "../ui";
import css from "./placeholder.module.css";

export function Setup() {
  const t = useT();
  return (
    <main className={css.page}>
      <Mark size={32} />
      <h1>{t("setup.heading")}</h1>
      <p>{t("setup.note")}</p>
    </main>
  );
}
