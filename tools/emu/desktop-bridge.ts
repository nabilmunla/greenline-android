// Steps 9 and 21 of the phone check (PLAN-TOOLS section 8) on the PC side, for tools/emu/emu.py: the DESKTOP app's
// own engine code (src/engine/mu.ts, src/ui/geom.ts; read only, not its window) makes and reads the files.
//   make <in.pdf> <out.pdf>   marks and measures emu.py's synthetic two-sheet file (gl-steps.pdf) and saves it;
//                             emu.py's steps-desktop case wants the result as gl-desktop.pdf in its output folder.
//   read <file.pdf>           lists each markup and, for a measurement, the number the desktop works out itself
//                             (step9-copy.pdf and step21-back.pdf, written by emu.py, must agree).
// Run with the desktop repo as the working folder (its node_modules), Node 22 and its tsx:
//   node node_modules/tsx/dist/cli.mjs <path>/desktop-bridge.ts make|read ...
// GL_DESKTOP_REPO (required): the desktop repo's folder. Synthetic files only.
import { readFileSync, writeFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';
if (!process.env.GL_DESKTOP_REPO) { console.error('set GL_DESKTOP_REPO to the desktop repo'); process.exit(2); }
const D = pathToFileURL(process.env.GL_DESKTOP_REPO + '/').href;
(async () => {
  const mu: any = await import(D + 'src/engine/mu.ts'), G: any = await import(D + 'src/ui/geom.ts');
  const [cmd, a, b] = process.argv.slice(2);
  const o: any = mu.open('x', new Uint8Array(readFileSync(a)));
  const KY = { k: G.PT_M * 100, label: '1:100', rot: 0 };
  const val = (kind: string, pts: any, s: any) => G.measureValue(kind, pts, s, null);
  if (cmd === 'make') {
    mu.setData('x', { scales: { '*': KY } });
    const L1 = [[100, 295], [400, 295]], A1 = [[450, 145], [650, 145], [650, 245], [450, 245]], L2 = [[300, 100], [300, 400]];
    const m = (kind: string, pts: any) => ({ kind, contents: val(kind, pts, KY), autoLabel: true, fmt: {}, labelSize: 12, color: [0.8, 0, 0], bw: 1.5 });
    mu.createAnnot('x', 0, { type: 'Line', line: L1, le: ['OpenArrow', 'OpenArrow'], ...m('measure-length', L1) });
    mu.createAnnot('x', 0, { type: 'Polygon', vertices: A1, ...m('measure-area', A1) });
    mu.createAnnot('x', 0, { type: 'Square', rect: [500, 380, 640, 480], color: [0, 0, 1], cloudy: 1 });
    mu.createAnnot('x', 0, { type: 'FreeText', rect: [100, 60, 260, 90], contents: 'DESKTOP', font: { size: 11, color: [0, 0, 0] }, kind: 'textbox' });
    mu.createAnnot('x', 1, { type: 'Line', line: L2, le: ['OpenArrow', 'OpenArrow'], ...m('measure-length', L2) });
    writeFileSync(b, mu.save('x'));
    mu.close('x'); mu.open('x', new Uint8Array(readFileSync(b)));
  }
  const data = mu.getData('x') as any, pages = o.pages;
  for (let p = 0; p < pages.length; p++) for (const n of mu.annots('x', p)) {
    const pts = n.vertices || n.line || [];
    const s = data.scales?.[String(p)] || data.scales?.['*'] || null;
    const want = n.kind?.startsWith('measure-') ? G.measureValue(n.kind, pts, s, n.fmt ?? G.LEGACY_FMT) : '';
    console.log(`Page ${p + 1}: ${n.type}${n.kind ? ' ' + n.kind : ''}${n.cloudy ? ' cloud' : ''} "${n.contents}"${want ? ' desktop works out "' + want + '"' : ''}${n.autoLabel ? ' auto' : ''}`);
  }
  console.log('scales', JSON.stringify(data.scales));
  process.exit(0);
})().catch((e) => { console.error(String(e && e.stack || e).slice(0, 600)); process.exit(1); });