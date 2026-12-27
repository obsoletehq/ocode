# ocode web app

The UI of `ocode ui`: React, strict TypeScript, Vite. The specification is `docs/DESIGN.md`, the API
`docs/API.md`.

```sh
npm ci                  # install scripts are off (.npmrc); nothing needs them
npm run dev:mock        # no server needed: invented sessions replay in the page
OCODE_PORT=4173 npm run dev   # against a running `ocode ui` on that port
npm run lint && npm run typecheck && npm test
npm run build           # writes ../crates/ocode-server/assets/
npm run clean           # puts the tracked placeholder page back
```

Mock scenarios: `/?scenario=expired`, `empty`, `offline`, `setup`.

## Built assets are not committed

CI and the release workflow run `npm run build` before `cargo build`. A plain `cargo build` embeds
`crates/ocode-server/assets/index.html`, a tracked page that says the UI was not built. A local build
overwrites it: run `npm run clean` before committing.

## Layout

| Path | What | Track |
| --- | --- | --- |
| `src/contract` | wire types, `Api`, store shapes, shared component props | A |
| `src/api`, `src/store` | HTTP, sockets, reducer, hooks (`store/hooks.ts`) | A |
| `src/ui`, `src/shell`, `src/styles`, `src/mock` | primitives, frame, tokens, mock server | A |
| `src/transcript`, `src/text` | conversation, Markdown, `CodeBlock` | B |
| `src/dock`, `src/new-session` | composer, approval, new session | C |
| `src/diff`, `src/panel`, `src/setup`, `src/settings` | `DiffView`, panel tabs, setup, settings | D |
| `src/i18n/en/*.ts` | one catalogue per track, read through `useT` | each |

The files of tracks B, C and D start as small placeholders: replace them, keep the exported names and props.

Rules that lint or the build enforce: no `dangerouslySetInnerHTML` or `innerHTML`; component CSS uses
tokens only; the built page has no inline script or style; initial JS stays under 180 KB compressed.
