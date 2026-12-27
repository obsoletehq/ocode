// node scripts/check-contrast.mjs: verifies every text/ground pair of tokens.css. Exit code 1 on a failure.
import { readFileSync } from 'node:fs';
const css = readFileSync(new URL('../src/styles/tokens.css', import.meta.url), 'utf8');
const block = s => Object.fromEntries([...css.slice(css.indexOf(s)).split('\n}')[0].matchAll(/--([\w-]+):\s*(#[0-9A-F]{6})/gi)].map(m => [m[1], m[2]]));
const lum = h => [1,3,5].map(i => parseInt(h.slice(i,i+2),16)/255).map(v => v<=.04045 ? v/12.92 : ((v+.055)/1.055)**2.4).reduce((a,c,i)=>a+c*[.2126,.7152,.0722][i],0);
const ratio = (a,b) => { const [x,y]=[lum(a),lum(b)].sort((p,q)=>q-p); return (x+.05)/(y+.05); };
const grounds = ['bg-frame','bg-surface','bg-raised','bg-hover','bg-active','bg-code'];
const syn = ['keyword','string','number','function','type','comment'].map(s=>'syn-'+s);
let bad = 0;
for (const [name, sel] of [['dark',':root, :root[data-theme="dark"]'],['light',':root[data-theme="light"]']]) {
  const t = block(sel); console.log(`\n${name}`);
  const row = (fg, bgs, min) => console.log(fg.padEnd(14), bgs.map(b => { const r = ratio(t[fg],t[b]); if (r<min) bad++; return `${b.replace('bg-','')} ${r.toFixed(2)}${r<min?' FAIL':''}`; }).join('  '));
  for (const f of ['fg','fg-2','fg-3','accent-fg','ok-fg','danger-fg','bypass-fg','link']) row(f, grounds, 4.5);
  row('accent-ink', ['accent','accent-hover'], 4.5);
  for (const s of ['accent','danger','bypass','ok']) { row(s+'-fg',[s+'-soft'],4.5); row('fg-2',[s+'-soft'],4.5); }
  for (const s of syn) row(s, ['bg-code','diff-add','diff-del','diff-add-word','diff-del-word'], 4.5);
  row('fg-3', ['diff-add','diff-del'], 4.5);
  row('line-control', ['bg-surface','bg-raised'], 3);
}
console.log(bad ? `\n${bad} FAIL` : '\nall pass'); process.exit(bad ? 1 : 0);
