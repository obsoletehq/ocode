import { Tooltip as Radix } from "radix-ui";
import { forwardRef, type ReactElement, type ReactNode } from "react";
import css from "./ui.module.css";

/** Put once at the root. */
export function TooltipProvider({ children }: { children: ReactNode }) {
  return <Radix.Provider delayDuration={500}>{children}</Radix.Provider>;
}

/** Never the only source of information. Passes its props on, so it can sit under another trigger. */
export const Tooltip = forwardRef<HTMLButtonElement, { content: ReactNode; shortcut?: string | undefined; children: ReactElement }>(
  function Tooltip({ content, shortcut, children, ...rest }, ref) {
    return (
      <Radix.Root>
        <Radix.Trigger asChild ref={ref} {...rest}>
          {children}
        </Radix.Trigger>
        <Radix.Portal>
          <Radix.Content className={css.tooltip} sideOffset={6} collisionPadding={8}>
            {content}
            {shortcut && <kbd>{shortcut}</kbd>}
          </Radix.Content>
        </Radix.Portal>
      </Radix.Root>
    );
  },
);
