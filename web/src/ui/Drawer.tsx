import { Dialog as Radix } from "radix-ui";
import type { ReactNode } from "react";
import { cx } from "./cx";
import css from "./ui.module.css";

export function Drawer({
  open,
  onClose,
  side,
  label,
  children,
}: {
  open: boolean;
  onClose(): void;
  side: "left" | "right";
  label: string;
  children: ReactNode;
}) {
  return (
    <Radix.Root open={open} onOpenChange={(next) => !next && onClose()}>
      <Radix.Portal>
        <Radix.Overlay className={css.scrim} style={{ zIndex: "var(--z-drawer)" }} />
        <Radix.Content
          className={cx(css.drawer, side === "left" ? css.drawerLeft : css.drawerRight)}
          aria-describedby={undefined}
        >
          <Radix.Title className="sr">{label}</Radix.Title>
          {children}
        </Radix.Content>
      </Radix.Portal>
    </Radix.Root>
  );
}
