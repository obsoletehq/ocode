import type { ProjectGroup } from "../contract/store";

/** Items in the order of `keys`; unknown ones keep their place after them. */
function place<T>(items: readonly T[], keys: readonly string[], key: (item: T) => string): T[] {
  const at = (item: T) => {
    const index = keys.indexOf(key(item));
    return index < 0 ? keys.length : index;
  };
  return [...items].sort((a, b) => at(a) - at(b));
}

/**
 * While the pointer or focus is in the list nothing moves: groups and rows keep the order they had,
 * and new ones go after them.
 */
export function holdOrder(groups: readonly ProjectGroup[], held: readonly ProjectGroup[] | null): ProjectGroup[] {
  if (!held) return [...groups];
  const order = held.map((group) => group.cwd);
  return place(groups, order, (group) => group.cwd).map((group) => ({
    ...group,
    sessions: place(
      group.sessions,
      held.find((other) => other.cwd === group.cwd)?.sessions.map((row) => row.summary.id) ?? [],
      (row) => row.summary.id,
    ),
  }));
}
