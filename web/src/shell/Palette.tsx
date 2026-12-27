import { useEffect, useId, useMemo, useState, type KeyboardEvent } from "react";
import { useLocation } from "wouter";
import type { SessionStatus } from "../contract/store";
import { useT } from "../i18n/core";
import { useApp } from "../store/context";
import { projectNames } from "../store/selectors";
import { uiStore, useUi } from "../store/ui";
import { Dialog, StatusGlyph } from "../ui";
import { commands, listedSessions } from "./commands";
import { score } from "./fuzzy";
import css from "./palette.module.css";

const RECENT = 5;
const MOST = 20;

interface Entry {
  id: string;
  label: string;
  run(): void;
  status?: SessionStatus;
  detail?: string;
  updated?: number;
  shortcut?: string;
}

export function Palette() {
  const open = useUi((state) => state.dialog === "palette");
  return open ? <PaletteDialog /> : null;
}

function PaletteDialog() {
  const t = useT();
  const app = useApp();
  const [, navigate] = useLocation();
  const [query, setQuery] = useState("");
  const [active, setActive] = useState(0);
  const listId = useId();
  const close = () => uiStore.getState().set({ dialog: null });

  const all = useMemo(() => {
    const rows = listedSessions(app);
    const names = projectNames([...new Set(rows.map((row) => row.summary.cwd))]);
    return {
      sessions: rows.map(
        (row): Entry => ({
          id: `session-${row.summary.id}`,
          status: row.status,
          label: row.summary.title || t("sidebar.untitled"),
          detail: names.get(row.summary.cwd) ?? "",
          updated: row.summary.updated_at,
          run: () => navigate(`/s/${encodeURIComponent(row.summary.id)}`),
        }),
      ),
      commands: commands(app, t, navigate),
    };
  }, [app, t, navigate]);

  const best = <T extends Entry>(items: T[]) =>
    items
      .map((item) => ({ item, points: score(query, `${item.label} ${item.detail ?? ""}`) }))
      .filter((found) => found.points > 0)
      .sort((a, b) => b.points - a.points)
      .map((found) => found.item);

  const waiting = all.sessions.filter((row) => row.status === "needs");
  const recent = all.sessions
    .filter((row) => row.status !== "needs")
    .sort((a, b) => (b.updated ?? 0) - (a.updated ?? 0))
    .slice(0, RECENT);
  const searching = query.trim() !== "";
  const groups: { name: string; items: Entry[] }[] = [
    { name: t("palette.sessions"), items: searching ? best(all.sessions).slice(0, MOST) : [...waiting, ...recent] },
    { name: t("palette.actions"), items: best(all.commands.filter((command) => command.group === "actions")) },
    { name: t("palette.settings"), items: searching ? best(all.commands.filter((command) => command.group === "settings")) : [] },
  ].filter((group) => group.items.length > 0);
  const flat = groups.flatMap((group) => group.items);
  const current = flat[Math.min(active, flat.length - 1)];

  useEffect(() => {
    if (current) document.getElementById(`${listId}-${current.id}`)?.scrollIntoView?.({ block: "nearest" });
  }, [current, listId]);

  const choose = (item: Entry) => {
    close();
    // After the dialog has returned focus, so the action can move it.
    setTimeout(item.run, 0);
  };
  const key = (event: KeyboardEvent) => {
    if (event.nativeEvent.isComposing) return;
    const step = event.key === "ArrowDown" ? 1 : event.key === "ArrowUp" ? -1 : 0;
    if (step && flat.length) {
      event.preventDefault();
      setActive((Math.min(active, flat.length - 1) + step + flat.length) % flat.length);
    } else if (event.key === "Enter" && current) {
      event.preventDefault();
      choose(current);
    }
  };

  return (
    <Dialog open onClose={close} title={t("palette.title")} hideTitle wide flush>
      <input
        className={css.query}
        role="combobox"
        aria-expanded="true"
        aria-controls={listId}
        aria-activedescendant={current ? `${listId}-${current.id}` : undefined}
        aria-label={t("palette.placeholder")}
        placeholder={t("palette.placeholder")}
        autoFocus
        value={query}
        onChange={(event) => {
          setQuery(event.target.value);
          setActive(0);
        }}
        onKeyDown={key}
      />
      <div id={listId} role="listbox" aria-label={t("palette.title")} className={css.results}>
        {groups.map((group) => (
          <div key={group.name} role="group" aria-label={group.name}>
            <div className={css.group} aria-hidden="true">
              {group.name}
            </div>
            {group.items.map((item) => (
              // The field keeps focus and handles the keys, as the combobox pattern does.
              // eslint-disable-next-line jsx-a11y/click-events-have-key-events
              <div
                key={item.id}
                id={`${listId}-${item.id}`}
                role="option"
                tabIndex={-1}
                aria-selected={item === current}
                className={css.option}
                onPointerMove={() => setActive(flat.indexOf(item))}
                onClick={() => choose(item)}
              >
                {item.status && <StatusGlyph status={item.status} />}
                <span className={css.label}>{item.label}</span>
                {item.detail && <span className={css.detail}>{item.detail}</span>}
                {item.shortcut && <kbd>{item.shortcut}</kbd>}
              </div>
            ))}
          </div>
        ))}
        {flat.length === 0 && <p className={css.empty}>{t("palette.empty")}</p>}
      </div>
    </Dialog>
  );
}
