import { useT } from "../i18n/core";
import { uiStore, useUi } from "../store/ui";
import { Dialog } from "../ui";
import css from "./palette.module.css";
import { shortcutRows } from "./shortcutRows";

export function ShortcutsDialog() {
  const t = useT();
  const open = useUi((state) => state.dialog === "shortcuts");
  return (
    <Dialog open={open} onClose={() => uiStore.getState().set({ dialog: null })} title={t("shortcuts.title")}>
      <table className={css.table}>
        <tbody>
          {shortcutRows().map(([name, combination]) => (
            <tr key={name}>
              <th scope="row">{t(name)}</th>
              <td>
                <kbd>{combination}</kbd>
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </Dialog>
  );
}
