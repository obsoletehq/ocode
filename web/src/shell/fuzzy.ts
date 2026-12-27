/** Palette matching: subsequences, also for text typed on a Russian layout by mistake. */
const EN = "qwertyuiop[]asdfghjkl;'zxcvbnm,.`";
const RU = "йцукенгшщзхъфывапролджэячсмитьбюё";

const swap = (text: string, from: string, to: string) => [...text].map((char) => to[from.indexOf(char)] ?? char).join("");

function scoreOne(query: string, text: string): number {
  const at = text.indexOf(query);
  if (at >= 0) return 1000 - at - (at === 0 || text[at - 1] === " " ? 0 : 100);
  let from = 0;
  let gaps = 0;
  for (const char of query) {
    const found = text.indexOf(char, from);
    if (found < 0) return 0;
    gaps += found - from;
    from = found + 1;
  }
  return Math.max(1, 500 - gaps);
}

/** 0 when it does not match. */
export function score(query: string, text: string): number {
  const needle = query.trim().toLowerCase();
  if (!needle) return 1;
  const hay = text.toLowerCase();
  return Math.max(scoreOne(needle, hay), scoreOne(swap(needle, RU, EN), hay), scoreOne(swap(needle, EN, RU), hay));
}
