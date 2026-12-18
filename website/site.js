const get = id => document.getElementById(id);
const video = document.querySelector('video');
const motion = get('motion');
function play() {
  video.play().then(() => {
    motion.hidden = false;
    motion.textContent = 'Pause background';
  }).catch(() => { motion.hidden = true; });
}
if (!matchMedia('(prefers-reduced-motion: reduce)').matches) play();
motion.onclick = () => {
  if (video.paused) return play();
  video.pause();
  motion.textContent = 'Play background';
};

const themes = {inferno:'#ff924f', arctic:'#69d9ff', emerald:'#68efb3', violet:'#c2a0ff', titanium:'#e2e8f0'};
const colors = Object.keys(themes);
let color = 'inferno';
try {
  const saved = localStorage.getItem('fixo-theme');
  if (colors.includes(saved)) color = saved;
} catch { /* Storage is optional. */ }
function theme() {
  document.documentElement.style.setProperty('--accent', themes[color]);
  get('theme').title = 'Change accent color · ' + color;
  get('theme').setAttribute('aria-label', get('theme').title);
}
theme();
get('theme').onclick = () => {
  color = colors[(colors.indexOf(color)+1) % colors.length];
  theme();
  try { localStorage.setItem('fixo-theme', color); } catch { /* Session only. */ }
};

function choices(id, select) {
  const buttons = Array.from(get(id).querySelectorAll('button'));
  function activate(index) {
    buttons.forEach((b, i) => b.setAttribute('aria-pressed', String(i === index)));
    select(index);
  }
  buttons.forEach((b, i) => { b.onclick = () => activate(i); });
  return activate;
}
const examples = [
  [get('cmd').textContent, get('out').textContent, get('explain').textContent],
  ['fixo-rs --allow-edit src/lib.rs --check "cargo test" /fix-tests',
   'test adds_two_numbers ... FAILED\n\n-    a - b\n+    a + b\n\ntest adds_two_numbers ... ok',
   'FIXO sends the failed check to your model, lets it edit the approved file and checks the result. A passing initial run skips the model.'],
  ['fixo-rs /runs\nfixo-rs show-run RUN_ID\nfixo-rs diff RUN_ID',
   'src/lib.rs\n\n-    a - b\n+    a + b',
   'Replace RUN_ID with the ID from /runs. Inspect the recorded checks and patch before you commit.']
];
choices('steps', i => {
  const [command, output, note] = examples[i];
  get('cmd').textContent = command;
  get('explain').textContent = note;
  get('out').replaceChildren();
  output.split('\n').forEach(line => {
    const span = document.createElement('span');
    if (line.startsWith('-') || line.endsWith('FAILED')) span.className = 'fail';
    if (line.startsWith('+') || line.endsWith('... ok')) span.className = 'pass';
    span.textContent = line + '\n';
    get('out').append(span);
  });
})(0);

const unix = get('installCmd').textContent;
const targets = [
  ['macos-15', 'macos-15-intel'],
  ['ubuntu-24.04-arm', 'ubuntu-24.04'],
  ['windows-11-arm', 'windows-2025']
];
choices('platforms', i => {
  get('artifacts').textContent = targets[i].map((id, n) =>
    (n ? 'x64' : 'ARM64') + '   fixo-rs-preview-' + id).join('\n');
  get('installCmd').textContent = i === 2 ?
    '.\\fixo-rs.exe --version\n.\\fixo-rs.exe doctor\n.\\fixo-rs.exe self-install "$env:LOCALAPPDATA\\Programs\\FIXO"' : unix;
  get('copy').textContent = 'Copy';
})(/Windows/i.test(navigator.userAgent) ? 2 : /Linux/i.test(navigator.userAgent) ? 1 : 0);
get('copy').onclick = async () => {
  try {
    await navigator.clipboard.writeText(get('installCmd').textContent);
    get('copy').textContent = 'Copied';
  } catch {
    const range = document.createRange();
    range.selectNodeContents(get('installCmd'));
    const selection = window.getSelection();
    selection.removeAllRanges();
    selection.addRange(range);
    get('copy').textContent = 'Selected';
  }
};
