// electron-builder afterPack hook (electron-builder.yml), run before the AppImage and deb are made.
// Linux: strips the debug info from the bundled codado, about 130 of its 180 MB (Windows keeps it in
// a .pdb that is never packaged). Symbols stay, so backtraces still name functions. The stripped file
// replaces the copy by rename, so a hard link back to target/release/codado is never written through.
const { execFileSync } = require('node:child_process');
const { chmodSync, existsSync, renameSync, rmSync, statSync } = require('node:fs');
const path = require('node:path');

exports.default = async function afterPack(context) {
  if (context.electronPlatformName !== 'linux') return;
  const bin = path.join(context.appOutDir, 'resources', 'bin', 'codado');
  if (!existsSync(bin)) return;
  const tmp = `${bin}.stripped`;
  const mb = (p) => `${(statSync(p).size / 1048576).toFixed(0)} MB`;
  try {
    const before = mb(bin);
    execFileSync('strip', ['--strip-debug', '-o', tmp, bin], { stdio: 'inherit' });
    chmodSync(tmp, 0o755);
    renameSync(tmp, bin);
    console.log(`  • stripped debug info  file=${path.relative(process.cwd(), bin)} size=${before} -> ${mb(bin)}`);
  } catch (e) {
    rmSync(tmp, { force: true });
    console.warn(`  • not stripping the bundled codado (${e.message}); the package keeps its debug info`);
  }
};
