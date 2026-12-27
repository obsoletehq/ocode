import { CircleAlert, Info } from "lucide-react";
import type { ReactNode } from "react";
import { cx } from "./cx";
import css from "./ui.module.css";

export function Notice({
  tone = "neutral",
  icon,
  title,
  children,
  actions,
  className,
}: {
  tone?: "neutral" | "danger";
  icon?: ReactNode;
  title?: string;
  children?: ReactNode;
  actions?: ReactNode;
  className?: string;
}) {
  const Fallback = tone === "danger" ? CircleAlert : Info;
  return (
    <div className={cx(css.notice, tone === "danger" && css.noticeDanger, className)} role={tone === "danger" ? "alert" : "status"}>
      {icon ?? <Fallback size={16} strokeWidth={1.75} aria-hidden="true" />}
      <div>
        {title && <p className={css.noticeTitle}>{title}</p>}
        {children && <div className={css.noticeText}>{children}</div>}
        {actions && <div className={css.noticeActions}>{actions}</div>}
      </div>
    </div>
  );
}

export function Horizon() {
  return <div className={css.horizon} aria-hidden="true" />;
}
