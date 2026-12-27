/**
 * Typed messages. English only for now: another language is a second set of catalogues typed as
 * `Translation` and a way to choose it here.
 */
import { dock } from "../en/dock";
import { panel } from "../en/panel";
import { shell } from "../en/shell";
import { transcript } from "../en/transcript";

export const messages = { ...shell, ...transcript, ...dock, ...panel };

export type Plural = { readonly [K in Intl.LDMLPluralRule]?: string } & { readonly other: string };
type Message = string | Plural;
export type MessageKey = keyof typeof messages;
export type Translation = Record<MessageKey, Message>;

type Params<S> = S extends `${string}{${infer P}}${infer Rest}` ? P | Params<Rest> : never;
type Text<M> = M extends Plural ? NonNullable<M[keyof M]> : M;
type Names<K extends MessageKey> = Params<Text<(typeof messages)[K]>>;
export type Args<K extends MessageKey> = [Names<K>] extends [never]
  ? []
  : [args: { [P in Names<K>]: string | number }];
export type TFunction = <K extends MessageKey>(key: K, ...args: Args<K>) => string;

export const locale = "en";
const plurals = new Intl.PluralRules(locale);
const numbers = new Intl.NumberFormat(locale);

/** A plural message is chosen by its `n` argument. */
export const t: TFunction = (key, ...[args]) => {
  const values: Record<string, string | number> = args ?? {};
  const message: Message = messages[key];
  const text =
    typeof message === "string" ? message : (message[plurals.select(Number(values.n))] ?? message.other);
  return text.replace(/\{(\w+)\}/g, (match, name: string) => {
    const value = values[name];
    if (value === undefined) return match;
    return typeof value === "number" ? numbers.format(value) : value;
  });
};

export function useT(): TFunction {
  return t;
}
