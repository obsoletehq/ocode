import { useEffect, useState, useSyncExternalStore } from "react";
import { widthOf, type Width } from "../store/ui";

function subscribe(listener: () => void) {
  window.addEventListener("resize", listener);
  return () => window.removeEventListener("resize", listener);
}

export function useWindowWidth(): number {
  return useSyncExternalStore(subscribe, () => window.innerWidth);
}

export function useWidth(): Width {
  return widthOf(useWindowWidth());
}

/** Re-renders on a slow clock, only while something shows an age. */
export function useNow(everyMs = 60_000): number {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), everyMs);
    return () => clearInterval(timer);
  }, [everyMs]);
  return now;
}

/** True once `active` has lasted `ms`: no spinner for quick loads. */
export function useDelayed(active: boolean, ms = 200): boolean {
  const [late, setLate] = useState(false);
  useEffect(() => {
    if (!active) return;
    const timer = setTimeout(() => setLate(true), ms);
    return () => {
      clearTimeout(timer);
      setLate(false);
    };
  }, [active, ms]);
  return active && late;
}

export const isMac = () => /Mac|iPhone|iPad/.test(navigator.platform);

/** `⌘K` on a Mac, `Ctrl+K` elsewhere. `mod`, `shift`, `alt` and `enter` are translated. */
export function keys(...parts: string[]): string {
  const mac = isMac();
  const names: Record<string, string> = mac
    ? { mod: "⌘", shift: "⇧", alt: "⌥", enter: "⏎" }
    : { mod: "Ctrl", shift: "Shift", alt: "Alt", enter: "Enter" };
  return parts.map((part) => names[part] ?? part).join(mac ? "" : "+");
}
