import type { Approval } from "../contract/types";
import type { TFunction } from "../i18n/core";

const EDIT_TOOLS = new Set(["edit", "write_file", "apply_patch", "Edit", "MultiEdit", "Write"]);

/** What a waiting session wants, for the sidebar. */
export function shortQuestion(t: TFunction, approval: Approval | undefined): string {
  if (!approval) return t("status.needs");
  const { category, tool } = approval;
  switch (category) {
    case "shell_destructive":
    case "shell_network":
    case "outside_worktree":
    case "write_outside":
    case "git_push":
    case "pr_create":
    case "web_access":
    case "computer_use":
      return t(`approval.${category}.short`);
    default:
      // `permission_rule` and categories a newer server may add.
      return t(tool && EDIT_TOOLS.has(tool) ? "approval.edit.short" : "approval.command.short");
  }
}
