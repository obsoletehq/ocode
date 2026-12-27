import { Select as RadixSelect, Switch as RadixSwitch, Tabs as RadixTabs } from "radix-ui";
import { Check, ChevronDown } from "lucide-react";
import { useRef, type KeyboardEvent, type ReactNode } from "react";
import css from "./ui.module.css";

export interface Option<T extends string> {
  value: T;
  label: string;
}

/** 2 to 5 options; arrows move and select. */
export function Segmented<T extends string>({
  label,
  options,
  value,
  onChange,
  disabled,
}: {
  label: string;
  options: readonly Option<T>[];
  value: T;
  onChange(value: T): void;
  disabled?: boolean;
}) {
  const group = useRef<HTMLDivElement>(null);
  const move = (event: KeyboardEvent) => {
    const step = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[event.key];
    if (!step || disabled) return;
    event.preventDefault();
    const at = options.findIndex((option) => option.value === value);
    const next = (at + step + options.length) % options.length;
    const option = options[next];
    if (!option) return;
    onChange(option.value);
    group.current?.querySelectorAll("button")[next]?.focus();
  };
  return (
    <div ref={group} className={css.segmented} role="radiogroup" aria-label={label}>
      {options.map((option) => (
        <button
          key={option.value}
          type="button"
          role="radio"
          className={css.segment}
          aria-checked={option.value === value}
          aria-disabled={disabled || undefined}
          tabIndex={option.value === value ? 0 : -1}
          onClick={() => !disabled && onChange(option.value)}
          onKeyDown={move}
        >
          {option.label}
        </button>
      ))}
    </div>
  );
}

export function Switch({
  label,
  checked,
  onChange,
  disabled,
}: {
  label: string;
  checked: boolean;
  onChange(checked: boolean): void;
  disabled?: boolean;
}) {
  return (
    <RadixSwitch.Root
      className={css.switch}
      aria-label={label}
      checked={checked}
      onCheckedChange={onChange}
      {...(disabled ? { disabled } : {})}
    >
      <RadixSwitch.Thumb className={css.thumb} />
    </RadixSwitch.Root>
  );
}

export function Select<T extends string>({
  label,
  options,
  value,
  onChange,
  disabled,
}: {
  label: string;
  options: readonly Option<T>[];
  value: T;
  onChange(value: T): void;
  disabled?: boolean;
}) {
  return (
    <RadixSelect.Root value={value} onValueChange={(next) => onChange(next as T)} {...(disabled ? { disabled } : {})}>
      <RadixSelect.Trigger className={css.select} aria-label={label}>
        <RadixSelect.Value />
        <ChevronDown size={16} strokeWidth={1.75} aria-hidden="true" />
      </RadixSelect.Trigger>
      <RadixSelect.Portal>
        <RadixSelect.Content className={css.menu} position="popper" sideOffset={4}>
          <RadixSelect.Viewport>
            {options.map((option) => (
              <RadixSelect.Item key={option.value} value={option.value} className={css.item}>
                <RadixSelect.ItemText>{option.label}</RadixSelect.ItemText>
                <RadixSelect.ItemIndicator>
                  <Check size={16} strokeWidth={1.75} aria-hidden="true" />
                </RadixSelect.ItemIndicator>
              </RadixSelect.Item>
            ))}
          </RadixSelect.Viewport>
        </RadixSelect.Content>
      </RadixSelect.Portal>
    </RadixSelect.Root>
  );
}

export function Tabs<T extends string>({
  label,
  tabs,
  value,
  onChange,
  children,
  className,
  listClassName,
}: {
  label: string;
  tabs: readonly { value: T; label: ReactNode }[];
  value: T;
  onChange(value: T): void;
  /** The body of the active tab. */
  children: ReactNode;
  className?: string;
  listClassName?: string;
}) {
  return (
    <RadixTabs.Root value={value} onValueChange={(next) => onChange(next as T)} className={className}>
      <div className={listClassName}>
        <RadixTabs.List className={css.tabs} aria-label={label}>
          {tabs.map((tab) => (
            <RadixTabs.Trigger key={tab.value} value={tab.value} className={css.tab}>
              {tab.label}
            </RadixTabs.Trigger>
          ))}
        </RadixTabs.List>
      </div>
      <RadixTabs.Content value={value} asChild>
        {children}
      </RadixTabs.Content>
    </RadixTabs.Root>
  );
}
