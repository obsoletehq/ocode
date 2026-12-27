import { useRef, type KeyboardEvent, type PointerEvent } from "react";
import { cx } from "../ui";
import css from "./shell.module.css";

const STEP = 16;

/** An 8 px hit area over a 1 px line. `edge` is the side of the resized part that it sits on. */
export function ResizeHandle({
  label,
  edge,
  value,
  min,
  max,
  onChange,
  onReset,
}: {
  label: string;
  edge: "left" | "right";
  value: number;
  min: number;
  max: number;
  onChange(width: number): void;
  onReset(): void;
}) {
  const start = useRef<{ x: number; width: number } | null>(null);
  const clamp = (width: number) => Math.round(Math.max(min, Math.min(max, width)));
  const grow = edge === "right" ? 1 : -1;

  const down = (event: PointerEvent<HTMLDivElement>) => {
    if (event.button !== 0) return;
    event.preventDefault();
    event.currentTarget.setPointerCapture(event.pointerId);
    start.current = { x: event.clientX, width: value };
  };
  const move = (event: PointerEvent) => {
    if (start.current) onChange(clamp(start.current.width + grow * (event.clientX - start.current.x)));
  };
  const key = (event: KeyboardEvent) => {
    const next = { ArrowLeft: value - grow * STEP, ArrowRight: value + grow * STEP, Home: min, End: max }[event.key];
    if (next === undefined) return;
    event.preventDefault();
    onChange(clamp(next));
  };

  return (
    // A focusable separator is the ARIA pattern for a resize handle.
    // eslint-disable-next-line jsx-a11y/no-noninteractive-element-interactions
    <div
      className={cx(css.handle, edge === "left" ? css.handleLeft : css.handleRight)}
      role="separator"
      // eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex
      tabIndex={0}
      aria-label={label}
      aria-orientation="vertical"
      aria-valuenow={value}
      aria-valuemin={min}
      aria-valuemax={max}
      onPointerDown={down}
      onPointerMove={move}
      onPointerUp={() => (start.current = null)}
      onPointerCancel={() => (start.current = null)}
      onDoubleClick={onReset}
      onKeyDown={key}
    />
  );
}
