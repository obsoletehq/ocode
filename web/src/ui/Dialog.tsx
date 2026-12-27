import { Dialog as Radix } from "radix-ui";
import type { ReactNode } from "react";
import { cx } from "./cx";
import css from "./ui.module.css";

/** Modal: traps focus, closes on Esc and outside, returns focus to the opener. */
export function Dialog({
  open,
  onClose,
  title,
  description,
  hideTitle,
  wide,
  flush,
  actions,
  children,
}: {
  open: boolean;
  onClose(): void;
  title: string;
  description?: string;
  hideTitle?: boolean;
  wide?: boolean;
  flush?: boolean;
  actions?: ReactNode;
  children?: ReactNode;
}) {
  return (
    <Radix.Root open={open} onOpenChange={(next) => !next && onClose()}>
      <Radix.Portal>
        <Radix.Overlay className={css.scrim} />
        <Radix.Content
          className={cx(css.dialog, wide && css.wide, flush && css.flush)}
          {...(description ? {} : { "aria-describedby": undefined })}
        >
          <Radix.Title className={hideTitle ? "sr" : css.dialogTitle}>{title}</Radix.Title>
          {description && <Radix.Description className={css.dialogBody}>{description}</Radix.Description>}
          {children}
          {actions && <div className={css.dialogActions}>{actions}</div>}
        </Radix.Content>
      </Radix.Portal>
    </Radix.Root>
  );
}
