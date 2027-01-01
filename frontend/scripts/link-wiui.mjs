// Local-only development hookup. No npm publication, absolute dependency spec,
// or generated vendored package is added to version control.
import {existsSync, lstatSync, mkdirSync, readFileSync, readlinkSync, realpathSync, symlinkSync, unlinkSync} from 'node:fs';
import {resolve, join} from 'node:path';
import {fileURLToPath} from 'node:url';

const base = fileURLToPath(new URL('../', import.meta.url));
const source = process.argv[2] || process.env.AGENTLINK_WIUI_ROOT;
if (!source) throw Error('Usage: node frontend/scripts/link-wiui.mjs <built WiUI checkout>');
const wiui = resolve(source);
const scope = join(base, 'node_modules', '@weimin96');
const packages = [
  ['wiui', 'ui', ['dist/index.js', 'styles/components/native-select.css']],
  ['wiui-interaction', 'interaction', ['dist/index.js']],
  ['wiui-tokens', 'tokens', ['theme.css']],
];
for (const [name, dir, files] of packages) {
  const root = join(wiui, 'packages', dir);
  const manifest = JSON.parse(readFileSync(join(root, 'package.json'), 'utf8'));
  if (manifest.name !== '@weimin96/' + name || files.some(file => !existsSync(join(root, file)))) {
    throw Error(`Build the supplied WiUI checkout first; missing/invalid package ${name}.`);
  }
}
mkdirSync(scope,{recursive:true});
for (const [name, dir] of packages) {
  const target = join(wiui, 'packages', dir);
  const link = join(scope, name);
  let current;
  try { current = lstatSync(link); } catch(error) { if(error.code!=='ENOENT')throw error; }
  if(current) {
    if (!current.isSymbolicLink()) throw Error(`Refusing to replace an installed non-link package: ${name}`);
    try { if (realpathSync(link) === realpathSync(target)) continue; } catch { /* This is only a stale development symlink. */ }
    if (typeof readlinkSync(link)!=='string') throw Error(`Invalid development link ${name}`);
    unlinkSync(link);
  }
  symlinkSync(target,link,process.platform==='win32'?'junction':'dir');
}
console.log('WiUI linked for local AgentLink development.');
