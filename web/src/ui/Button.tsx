import { forwardRef, type ButtonHTMLAttributes, type ReactNode } from "react";
import { cx } from "./cx";
import css from "./ui.module.css";
import { Tooltip } from "./Tooltip";
import { StatusGlyph } from "./StatusGlyph";

export interface ButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: "primary" | "default" | "quiet";
  large?: boolean;
  icon?: ReactNode;
  shortcut?: string;
  /** Why the button cannot be used; shown as a tooltip and keeps it focusable. */
  disabledReason?: string;
  busy?: boolean;
}

export const Button = forwardRef<HTMLButtonElement, ButtonProps>(function Button(
  { variant = "default", large, icon, shortcut, disabledReason, busy, className, children, onClick, ...rest },
  ref,
) {
  const inert = Boolean(disabledReason) || busy;
  const button = (
    <button
      ref={ref}
      type="button"
      {...rest}
      aria-disabled={inert || undefined}
      aria-busy={busy || undefined}
      className={cx(
        css.button,
        variant === "primary" && css.primary,
        variant === "quiet" && css.quiet,
        large && css.large,
        className,
      )}
      onClick={inert ? (event) => event.preventDefault() : onClick}
    >
      {busy ? <StatusGlyph status="running" decorative /> : icon}
      {children}
      {shortcut && <kbd aria-hidden="true">{shortcut}</kbd>}
    </button>
  );
  return disabledReason ? <Tooltip content={disabledReason}>{button}</Tooltip> : button;
});

export interface IconButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  label: string;
  shortcut?: string;
  /** For toggles. */
  pressed?: boolean;
}

export const IconButton = forwardRef<HTMLButtonElement, IconButtonProps>(function IconButton(
  { label, shortcut, pressed, className, children, ...rest },
  ref,
) {
  return (
    <Tooltip content={label} shortcut={shortcut}>
      <button
        ref={ref}
        type="button"
        aria-label={label}
        aria-pressed={pressed}
        {...rest}
        className={cx(css.icon, className)}
      >
        {children}
      </button>
    </Tooltip>
  );
});
