import { DropdownMenu as Radix } from "radix-ui";
import type { ComponentProps, ReactElement, ReactNode } from "react";
import { cx } from "./cx";
import css from "./ui.module.css";

/** A dropdown menu with arrows and type-ahead. Children are `MenuItem`s. */
export function Menu({
  trigger,
  children,
  align = "start",
  onOpenChange,
  className,
}: {
  trigger: ReactElement;
  children: ReactNode;
  align?: "start" | "end";
  onOpenChange?: (open: boolean) => void;
  className?: string;
}) {
  return (
    <Radix.Root {...(onOpenChange ? { onOpenChange } : {})}>
      <Radix.Trigger asChild>{trigger}</Radix.Trigger>
      <Radix.Portal>
        <Radix.Content className={cx(css.menu, className)} align={align} sideOffset={4} collisionPadding={8}>
          {children}
        </Radix.Content>
      </Radix.Portal>
    </Radix.Root>
  );
}

export function MenuItem({ className, ...props }: ComponentProps<typeof Radix.Item>) {
  return <Radix.Item className={cx(css.item, className)} {...props} />;
}

export function MenuSeparator() {
  return <Radix.Separator className={css.separator} />;
}
