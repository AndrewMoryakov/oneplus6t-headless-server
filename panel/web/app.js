'use strict';
// Every string from the phone goes in as a text node, never as HTML.

const store = {
  get: k => localStorage.getItem('panel.' + k),
  set: (k, v) => localStorage.setItem('panel.' + k, v),
};
let lang = store.get('lang') || (navigator.language.startsWith('ru') ? 'ru' : 'en');
const T = (ru, en) => (lang === 'ru' ? ru : en);

// Power from the cable is what the charger reports, not the state of the USB network.
const cabled = m => m.chargers.some(c => c.online === 1);
const modeName = id => ({ economical: T('Экономичный', 'Economical'), balanced: T('Сбалансированный', 'Balanced'), performance: T('Производительный', 'Performance') })[id];
const when = seconds => new Date(seconds * 1000).toLocaleString(lang, { day: '2-digit', month: '2-digit', hour: '2-digit', minute: '2-digit' });

// -- DOM ----------------------------------------------------------------------

function make(node, attrs, children) {
  for (const [k, v] of Object.entries(attrs || {})) {
    if (k.startsWith('on')) node.addEventListener(k.slice(2), v);
    else if (v === true) node.setAttribute(k, '');
    else if (v !== false && v != null) node.setAttribute(k, v);
  }
  for (const c of children.flat(3)) {
    if (c != null && c !== false) node.append(c.nodeType ? c : document.createTextNode(c));
  }
  return node;
}
function h(tag, attrs, ...children) {
  if (attrs && (attrs.nodeType || typeof attrs !== 'object' || Array.isArray(attrs))) {
    children.unshift(attrs); attrs = null;
  }
  const [name, ...classes] = tag.split('.');
  const node = document.createElement(name || 'div');
  if (classes.length) node.className = classes.join(' ');
  return make(node, attrs, children);
}
const svg = (tag, attrs, ...children) =>
  make(document.createElementNS('http://www.w3.org/2000/svg', tag), attrs, children);
const fill = (node, ...children) => { node.replaceChildren(); make(node, null, children); return node; };
const $ = id => document.getElementById(id);

const bytes = n => {
  const units = lang === 'ru' ? ['Б', 'КБ', 'МБ', 'ГБ', 'ТБ'] : ['B', 'KB', 'MB', 'GB', 'TB'];
  let i = 0;
  while (n >= 1024 && i < 4) { n /= 1024; i++; }
  return (n >= 100 || i === 0 ? Math.round(n) : n.toFixed(1)) + ' ' + units[i];
};
const duration = s => {
  const d = Math.floor(s / 86400), hh = Math.floor(s % 86400 / 3600), m = Math.floor(s % 3600 / 60);
  return (d ? d + T(' д ', 'd ') : '') + (d || hh ? hh + T(' ч ', 'h ') : '') + m + T(' мин', 'm');
};
const ghz = khz => (khz / 1e6).toFixed(2) + T(' ГГц', ' GHz');

const tip = {
  show(text, x, y) {
    const el = $('tip');
    el.textContent = text; el.hidden = false;
    el.style.left = Math.min(x + 14, innerWidth - el.offsetWidth - 8) + 'px';
    el.style.top = Math.min(y + 14, innerHeight - el.offsetHeight - 8) + 'px';
  },
  hide() { $('tip').hidden = true; },
};
const hover = (node, text) => {
  node.addEventListener('pointermove', e => tip.show(text(), e.clientX, e.clientY));
  node.addEventListener('pointerleave', tip.hide);
  return node;
};

function toast(text, bad) {
  const node = h('div.toast' + (bad ? '.bad' : ''), text);
  $('toasts').append(node);
  setTimeout(() => node.remove(), bad ? 9000 : 4000);
}

function dialog(title, body, buttons, wide, opened) {
  return new Promise(resolve => {
    const box = h('dialog' + (wide ? '.wide' : ''));
    const done = value => { box.close(); box.remove(); resolve(value); };
    const form = h('form', { method: 'dialog', onsubmit: e => { e.preventDefault(); done(buttons.at(-1).value()); } },
      h('h2', title), body,
      h('div.buttons', buttons.map(b => h('button' + (b.cls || ''), {
        type: b === buttons.at(-1) ? 'submit' : 'button',
        onclick: b === buttons.at(-1) ? null : () => done(b.value()),
      }, b.label))));
    box.append(form);
    box.addEventListener('cancel', e => { e.preventDefault(); done(null); });
    document.body.append(box);
    box.showModal();
    if (opened) opened(done);
  });
}
const ask = (title, body, okLabel) => dialog(title, body, [
  { label: T('Отмена', 'Cancel'), value: () => false },
  { label: okLabel, cls: '.primary', value: () => true },
]);
const askText = (title, text, type, okLabel) => {
  const input = h('input', { type, autocomplete: 'off', 'aria-label': title });
  setTimeout(() => input.focus(), 30);
  return dialog(title, [typeof text === 'string' ? h('p', text) : text, input], [
    { label: T('Отмена', 'Cancel'), value: () => null },
    { label: okLabel, cls: '.primary', value: () => input.value },
  ]);
};

// -- server -------------------------------------------------------------------

class Unauthorised extends Error {}
// Proof of a PIN entry; it goes away with the tab.
const session = {
  get: () => sessionStorage.getItem('panel.session') || '',
  set: v => sessionStorage.setItem('panel.session', v),
  clear: () => sessionStorage.removeItem('panel.session'),
};
localStorage.removeItem('panel.key');
const post = async (path, body) => {
  const res = await fetch(path, { method: 'POST', headers: { 'Content-Type': 'application/json', 'X-Panel-Session': session.get() }, body: JSON.stringify(body) });
  return { status: res.status, data: await res.json() };
};
async function request(path, body) {
  const headers = { 'X-Panel-Session': session.get() };
  if (body) headers['Content-Type'] = 'application/json';
  const res = await fetch(path, { method: body ? 'POST' : 'GET', headers, body: body && JSON.stringify(body) });
  if (res.status === 401) { if (!locked) signin(); throw new Unauthorised(); }
  const data = await res.json();
  if (!res.ok) throw new Error(data.error || res.statusText);
  return data;
}

async function unlock() {
  const password = await askText(T('Права администратора', 'Administrator rights'),
    T('Введите пароль sudo на телефоне. Он не сохраняется; права закроются сами через 10 минут без действий.',
      'Enter the phone’s sudo password. It is not stored; rights close after 10 idle minutes.'),
    'password', T('Открыть', 'Unlock'));
  if (!password) return false;
  try {
    await request('/api/unlock', { password });
    toast(T('Права администратора открыты', 'Administrator rights unlocked'));
    tick();
    return true;
  } catch (e) {
    const wait = /^too many wrong sudo passwords.*?(\d+) min$/.exec(e.message);
    toast(wait ? T(`Слишком много неверных паролей. Следующая попытка через ${wait[1]} мин`, `Too many wrong passwords. The next try is possible in ${wait[1]} min`)
      : e.message.startsWith('could not open a root session') ? T('Не удалось открыть сеанс root, причина в журнале панели', 'Could not open a root session, the panel’s log says why')
      : e.message.includes('password') ? T('Телефон не принял пароль', 'The phone did not accept the password') : e.message, true);
    return false;
  }
}

const WHY = {
  access: () => T('Это может отрезать доступ к телефону. Экрана у него нет: если связь пропадёт, поможет только перезагрузка кнопкой или перепрошивка.',
    'This can cut off access to the phone. It has no screen: if the link drops, only a button reboot or a reflash helps.'),
  network: () => T('Сеть изменится. Если панель ходит на телефон по Wi-Fi, она его потеряет, и вернуть связь отсюда не получится: только по SSH через USB-кабель.',
    'The network will change. If the panel reaches the phone over Wi-Fi it will lose it and cannot undo this: only SSH over the USB cable can.'),
  careful: () => T('Изменение с заметными последствиями.', 'A change with noticeable consequences.'),
  battery: () => T('Батарея будет садиться быстрее, даже когда телефон ничем не занят. Режим останется и после перезагрузки, пока не выбрать другой или не сдвинуть переключатель.', 'The battery will drain faster, even while the phone is idle. The mode stays after a reboot too, until another is chosen or the slider is moved.'),
  power: () => T('Выключенный телефон включается только кнопкой на нём самом.',
    'A powered-off phone can only be started with its own button.'),
  pin: () => T('Это последняя попытка, или телефон не знает, сколько их осталось. После неверного PIN SIM может заблокироваться, и понадобится PUK.',
    'This is the last try, or the phone does not know how many are left. A wrong PIN can block the SIM, and the PUK is then needed.'),
};

// What exactly is about to happen, shown in every confirmation.
function describe(method, p) {
  const verbs = {
    start: T('Запустить', 'Start'), stop: T('Остановить', 'Stop'), restart: T('Перезапустить', 'Restart'), enable: T('Включить в автозапуск', 'Enable at boot'),
    disable: T('Убрать из автозапуска', 'Disable at boot'), mask: T('Заблокировать', 'Mask'), unmask: T('Разблокировать', 'Unmask'),
  };
  switch (method) {
    case 'service_action': return `${verbs[p.action]}: ${p.unit}`;
    case 'power_action': return p.action === 'reboot' ? T('Перезагрузить телефон', 'Reboot the phone') : T('Выключить телефон', 'Power off the phone');
    case 'wifi_connect': return T(`Подключиться к сети «${p.ssid}»`, `Join the network “${p.ssid}”`);
    case 'wifi_forget': return T(`Забыть сеть «${p.name}»`, `Forget the network “${p.name}”`);
    case 'wifi_radio': return T('Выключить Wi-Fi', 'Turn Wi-Fi off');
    case 'package_action': {
      const more = (p.with || []).filter(n => n !== p.name);
      return T(`Удалить пакет ${p.name}`, `Remove the package ${p.name}`)
        + (more.length ? T(`. Вместе с ним уйдут ещё ${more.length}: `, `. With it go ${more.length} more: `) + more.slice(0, 30).join(', ') + (more.length > 30 ? '…' : '') : '');
    }
    case 'process_signal': return T(`Послать ${p.signal} процессу ${p.pid}`, `Send ${p.signal} to process ${p.pid}`);
    case 'set_autosuspend': return T('Снова разрешить засыпание', 'Allow auto-suspend again');
    case 'set_graphics': return T('Выключить графическую оболочку', 'Switch off the graphical shell');
    case 'ssh_apply': return p.settings && p.settings.password_login === 'no' ? T('Запретить вход по паролю', 'Turn password sign-in off') : T('Изменить настройки SSH', 'Change the SSH settings');
    case 'ssh_key_add': return T('Дать вход по ключу ', 'Allow sign-in with the key ') + (p.key.split(/\s+/).slice(2).join(' ') || p.key.slice(0, 40));
    case 'ssh_key_remove': return T('Удалить ключ ', 'Remove the key ') + p.label;
    case 'ssh_disconnect': return T('Отключить сеанс с ', 'Disconnect the session from ') + p.label;
    case 'set_password': return T('Сменить пароль пользователя телефона', 'Change the phone user’s password');
    case 'app_save': return T(`Программа «${p.name}» будет запускаться на телефоне сама${p.as_root ? ', с правами root' : ''}`, `The program “${p.name}” will run on the phone by itself${p.as_root ? ', as root' : ''}`);
    case 'app_remove': return T(`Удалить программу «${p.name}»`, `Remove the program “${p.name}”`);
    case 'port_open': return T('В файрволе есть чужие временные правила, перезагрузка правил их уберёт', 'The firewall holds rules added by another program; reloading drops them');
    case 'camera_delete': return T(`Удалить снимок ${p.name}`, `Delete the photo ${p.name}`);
    case 'mirror_set': return T('Брать пакеты с ', 'Take packages from ') + p.base;
    case 'mirror_restore': return T('Вернуть исходный список репозиториев', 'Restore the original repository list');
    case 'kernel_set':
      if (p.kind === 'module_unload') return T(`Выгрузить модуль ${p.target}`, `Unload the module ${p.target}`);
      if (p.kind === 'module_blacklist') return T(`Запретить модуль ${p.target}`, `Block the module ${p.target}`);
      return `${p.target} = ${p.value}`;
    case 'mode_set': return T('Производительный режим от батареи', 'Performance on battery');
    case 'mobile_pin': return T('Отправить PIN в SIM-карту', 'Send the PIN to the SIM');
    default: return method;
  }
}

// Calls the phone, asking for rights or confirmation when the phone wants them.
async function call(method, params = {}) {
  for (;;) {
    try {
      return (await request('/api/call', { method, params })).result;
    } catch (e) {
      const wanted = /^confirm:([\s\S]*):(\w+)$/.exec(e.message);
      if (e.message === 'needs-root') {
        if (await unlock()) continue;
        throw new Error('cancelled');
      }
      if (wanted) {
        const [, name, why] = wanted;
        const what = h('p', h('strong', describe(method, params)));
        if (why === 'access') {
          const typed = await askText(T('Опасное действие', 'Risky action'),
            [what, h('p', WHY.access() + ' ' + T(`Чтобы продолжить, введите: ${name}`, `To continue, type: ${name}`))], 'text', T('Продолжить', 'Continue'));
          if (typed !== name) throw new Error('cancelled');
        } else if (!await ask(T('Подтвердите', 'Please confirm'), [what, h('p', WHY[why]())], T('Продолжить', 'Continue'))) {
          throw new Error('cancelled');
        }
        params = { ...params, confirm: name };
        continue;
      }
      throw e;
    }
  }
}

// What the phone refuses, in the reader's language.
function plain(message) {
  const vital = /^not removed, the phone needs what would go with it: (.*)$/.exec(message);
  if (vital) return T('Не удалено. Вместе с этим пакетом ушло бы то, без чего телефон не включится или пропадёт из сети: ', 'Not removed. With this package would go what the phone needs to start or to stay on the network: ') + vital[1];
  const kept = /^(\S+) must not be stopped, its settings forbid it$/.exec(message);
  if (kept) return T(`Не остановлено: службу ${kept[1]} останавливать нельзя, так задано в её настройках`, `Not stopped: ${kept[1]} must not be stopped, its settings forbid it`);
  const pinned = /^(\S+) stays loaded: /.exec(message);
  if (pinned) return T(`Не выгружено: без ${pinned[1]} ядро падает. Убрать его можно только перезагрузкой`, `Not unloaded: taking ${pinned[1]} out crashes the kernel. Only a reboot removes it`);
  const held = /^the power mode \((\w+)\) holds this value/.exec(message);
  if (held) return T(`Не изменено: сейчас это значение держит режим «${modeName(held[1])}» и скоро перезаписал бы его. Сначала выбери «Сбалансированный» в разделе «Система»`, `Not changed: the “${modeName(held[1])}” power mode holds this value and would soon overwrite it. Choose “Balanced” on the System page first`);
  const notAdded = /^not added: (\S+) /.exec(message);
  if (notAdded) return T(`Не установлено: без пакета ${notAdded[1]} телефон не включится или пропадёт из сети, а повторная установка сняла бы закреплённую версию. Если это и правда нужно, сделай это в консоли, указав версию: apk add имя=версия`, `Not installed: the phone needs ${notAdded[1]} to start or to stay on the network, and installing it again would drop the version it is held at. If you really mean it, use the console and name the version: apk add name=version`);
  if (message.startsWith('still changing packages')) return T('Пакеты ещё меняются. Прерывать это нельзя, поэтому телефон продолжает сам. Загляните сюда через несколько минут', 'Packages are still being changed. That is never stopped half-way, the phone goes on by itself. Look again in some minutes');
  return mobileSays(message);
}

// Run an action, report the outcome, then refresh the view.
async function act(method, params, message, after) {
  try {
    const result = await call(method, params);
    if (message) toast(message);
    if (after) await after(result);
    return result;
  } catch (e) {
    if (e.message !== 'cancelled') toast(plain(e.message), true);
    return undefined;
  }
}

// A change that undoes itself unless it is kept.
async function keepOrRevert(seconds, { title, hint, keep, revert, after }) {
  let left = seconds, close = null;
  const count = h('strong');
  const down = () => { count.textContent = Math.max(0, left); if (left-- <= 0 && close) close('late'); };
  down();
  const clock = setInterval(down, 1000);
  const answer = await dialog(title, [
    h('p', T('Уже действует. Без подтверждения всё вернётся как было через ', 'In effect. Without a confirmation it is undone in '), count, T(' с.', ' s.')),
    h('p.muted', hint),
  ], [{ label: T('Вернуть как было', 'Revert'), value: () => 'revert' }, { label: T('Оставить', 'Keep'), cls: '.primary', value: () => 'keep' }], false, done => { close = done; });
  clearInterval(clock);
  if (answer === 'keep') await act(keep, {}, T('Изменение сохранено', 'The change is kept'));
  else if (answer === 'late') toast(T('Время вышло, всё вернулось как было', 'Time ran out, it is back as before'), true);
  else await act(revert, {}, T('Вернули как было', 'Reverted'));
  await after();
}

// -- charts -------------------------------------------------------------------

// One or two series on a shared scale, with a crosshair readout.
function spark(series, { max, min = 0, format }) {
  const node = svg('svg', { class: 'spark', viewBox: '0 0 300 56', preserveAspectRatio: 'none', role: 'img' });
  const draw = () => {
    const rows = live.history.slice(-150);
    const values = series.map(s => rows.map(r => r[s.key]));
    const top = max || Math.max(1e-9, ...values.flat().filter(v => v != null)) * 1.15;
    const span = Math.max(30, rows.length);
    const x = i => (i + span - rows.length) * 300 / (span - 1);
    const y = v => 54 - (Math.max(min, v) - min) / (top - min || 1) * 50;
    fill(node, svg('line', { class: 'grid', x1: 0, x2: 300, y1: 54, y2: 54 }));
    series.forEach((s, j) => {
      const points = values[j].map((v, i) => `${x(i).toFixed(1)},${y(v ?? min).toFixed(1)}`);
      if (points.length < 2) return;
      if (series.length === 1) node.append(svg('path', { class: 'wash', d: `M${points.join('L')}L300,54L${x(0)},54Z`, style: `fill:var(${s.color})` }));
      node.append(svg('path', { d: 'M' + points.join('L'), style: `stroke:var(${s.color})` }));
    });
    node.setAttribute('aria-label', series.map((s, j) => `${s.name}: ${format(values[j].at(-1) ?? 0)}`).join(', '));
  };
  node.addEventListener('pointermove', e => {
    const rows = live.history.slice(-150), box = node.getBoundingClientRect();
    const span = Math.max(30, rows.length);
    const i = Math.round((e.clientX - box.left) / box.width * (span - 1)) - (span - rows.length);
    const row = rows[i];
    if (!row) return tip.hide();
    draw();
    const px = (i + span - rows.length) * 300 / (span - 1);
    node.append(svg('line', { class: 'cross', x1: px, x2: px, y1: 0, y2: 54 }));
    const ago = Math.round(rows.at(-1).t - row.t);
    tip.show(series.map(s => `${s.name}: ${format(row[s.key] ?? 0)}`).join('\n') + '\n' + T(`${ago} с назад`, `${ago}s ago`), e.clientX, e.clientY);
  });
  node.addEventListener('pointerleave', () => { tip.hide(); draw(); });
  node.draw = draw;
  return node;
}

// Temperature to a step on the single-hue heat ramp.
function heat(t) {
  if (t == null) return 'var(--heat0)';
  const stops = [[25, 0], [42, 1], [62, 2], [85, 3]];
  if (t <= stops[0][0]) return 'var(--heat0)';
  for (let i = 1; i < stops.length; i++) {
    if (t <= stops[i][0]) {
      const share = Math.round((t - stops[i - 1][0]) / (stops[i][0] - stops[i - 1][0]) * 100);
      return `color-mix(in oklab, var(--heat${stops[i][1]}) ${share}%, var(--heat${stops[i - 1][1]}))`;
    }
  }
  return 'var(--heat3)';
}

const zone = (m, pattern) => {
  const found = m.thermal.filter(([name]) => pattern.test(name)).map(z => z[1]);
  return found.length ? Math.max(...found) : null;
};
const deg = t => (t == null ? '–' : Math.round(t) + ' °C');

// The signature view: a schematic of the phone's insides, lit by live readings.
function xray() {
  const root = svg('svg', { viewBox: '0 0 280 580', role: 'img', 'aria-label': T('Схема телефона с температурами', 'Phone schematic with temperatures') });
  const info = {};
  const part = (key, x, y, w, ht, r = 8) => {
    const rect = svg('rect', { class: 'part', x, y, width: w, height: ht, rx: r, fill: 'var(--heat0)' });
    hover(rect, () => info[key] || '');
    root.append(rect);
    return rect;
  };
  const label = (x, y, text, cls, anchor = 'middle') => {
    const node = svg('text', { x, y, class: (cls || '') + ' halo', 'text-anchor': anchor }, text);
    root.append(node);
    return node;
  };
  root.append(svg('rect', { class: 'shell', x: 8, y: 6, width: 264, height: 568, rx: 38 }));
  root.append(svg('rect', { class: 'shell', x: 278 - 6, y: 150, width: 5, height: 56, rx: 2 }));
  root.append(svg('rect', { class: 'shell', x: 3, y: 130, width: 5, height: 80, rx: 2 }));

  const camera = part('camera', 116, 26, 48, 74, 24);
  root.append(svg('circle', { class: 'shell', cx: 140, cy: 46, r: 12 }), svg('circle', { class: 'shell', cx: 140, cy: 76, r: 12 }));
  const flash = svg('circle', { class: 'part', cx: 190, cy: 44, r: 9, fill: 'var(--heat0)' });
  hover(flash, () => T('Вспышка: управление в разделе «Железо»', 'Flash: controlled on the Hardware page'));
  root.append(flash);
  const radio = part('radio', 28, 40, 72, 60);
  label(64, 66, 'Wi-Fi'); const radioSub = label(64, 82, '', 'sub');

  label(28, 122, 'Snapdragon 845', 'sub', 'start');
  const soc = part('soc', 24, 130, 154, 138, 10);
  const cores = [], fills = [];
  for (let i = 0; i < 8; i++) {
    const big = i >= 4, x = 34 + (i % 4) * 35, y = big ? 142 : 184, size = big ? 30 : 27;
    cores.push(part('cpu' + i, x, y, size, big ? 34 : 29, 5));
    const bar = svg('rect', { x: x + 3, width: size - 6, y: y, height: 0, rx: 2, fill: 'var(--s1)', 'pointer-events': 'none' });
    fills.push({ bar, bottom: y + (big ? 31 : 26), room: big ? 28 : 23 });
    root.append(bar);
  }
  const gpu = part('gpu', 34, 222, 66, 36); label(67, 244, 'GPU');
  const dsp = part('dsp', 106, 222, 62, 36); label(137, 244, 'DSP');
  const ram = part('ram', 188, 130, 68, 66); label(222, 160, T('ОЗУ', 'RAM')); const ramSub = label(222, 176, '', 'sub');
  const disk = part('disk', 188, 202, 68, 66); label(222, 232, T('Диск', 'Disk')); const diskSub = label(222, 248, '', 'sub');

  const cell = part('battery', 30, 284, 220, 240, 14);
  const level = svg('rect', { x: 36, width: 208, y: 290, height: 228, rx: 10, fill: 'var(--s3)', opacity: .22, 'pointer-events': 'none' });
  root.append(level);
  const percent = label(140, 396, '', ''); percent.setAttribute('style', 'font-size:40px;font-weight:650');
  label(140, 420, T('Батарея', 'Battery'), 'sub'); const cellSub = label(140, 436, '', 'sub');
  const usb = part('usb', 108, 540, 64, 20, 10); label(140, 554, 'USB', 'sub');

  root.update = m => {
    cores.forEach((c, i) => {
      const t = zone(m, new RegExp(`^cpu${i}-`)), used = m.cpu[i + 1] || 0;
      c.setAttribute('fill', heat(t));
      const f = fills[i], size = f.room * used / 100;
      f.bar.setAttribute('height', size); f.bar.setAttribute('y', f.bottom - size);
      info['cpu' + i] = `${T('Ядро', 'Core')} ${i} (${i < 4 ? T('энергоэффективное', 'efficiency') : T('производительное', 'performance')})\n${T('Загрузка', 'Load')}: ${Math.round(used)} %\n${ghz(m.freq[i])}\n${deg(t)}`;
    });
    const set = (node, key, t, text) => { node.setAttribute('fill', heat(t)); info[key] = text + '\n' + deg(t); };
    set(soc, 'soc', zone(m, /^cluster/), T('Процессор', 'Processor'));
    set(gpu, 'gpu', zone(m, /^gpu/), `GPU ${Math.round(m.gpu.freq / 1e6)} MHz`);
    set(dsp, 'dsp', zone(m, /^q6/), T('Сигнальные процессоры', 'Signal processors') + '\n' + m.remoteproc.map(r => r[0] + ': ' + r[1]).join('\n'));
    set(camera, 'camera', zone(m, /^camera/), T('Камера', 'Camera'));
    set(radio, 'radio', zone(m, /^wlan|^modem/), m.wifi ? `${m.wifi.ssid}\n${T('сигнал', 'signal')} ${m.wifi.signal}/100` : T('Wi-Fi не подключён', 'Wi-Fi not connected'));
    radioSub.textContent = m.wifi ? m.wifi.signal + ' %' : T('нет', 'off');
    const used = 1 - m.mem.available / m.mem.total;
    set(ram, 'ram', zone(m, /^mem/), `${T('Память', 'Memory')}: ${bytes(m.mem.total - m.mem.available)} / ${bytes(m.mem.total)}`);
    ramSub.textContent = Math.round(used * 100) + ' %';
    info.disk = `${T('Занято', 'Used')}: ${bytes(m.disk.used)} / ${bytes(m.disk.total)}`;
    diskSub.textContent = Math.round(m.disk.used / m.disk.total * 100) + ' %';
    const b = m.battery || {};
    cell.setAttribute('fill', heat(b.temp));
    level.setAttribute('height', 228 * (b.capacity || 0) / 100);
    level.setAttribute('y', 518 - 228 * (b.capacity || 0) / 100);
    percent.textContent = (b.capacity ?? '–') + ' %';
    cellSub.textContent = `${deg(b.temp)}, ${(b.voltage || 0).toFixed(2)} ${T('В', 'V')}`;
    info.battery = m.battery ? `${T('Батарея', 'Battery')}: ${b.status}\n${deg(b.temp)}` : T('Батареи нет', 'No battery');
    const power = cabled(m);
    usb.setAttribute('fill', power ? 'color-mix(in oklab, var(--good) 45%, var(--heat0))' : 'var(--heat0)');
    info.usb = power ? T('Питание по кабелю есть', 'Powered by the cable')
      : m.battery ? T('Кабеля нет, телефон работает от батареи', 'No cable, running on the battery') : T('Про питание ничего не известно', 'Nothing is known about the power');
  };
  return root;
}

// -- live state ---------------------------------------------------------------

const live = { history: [], seq: 0, state: null };
let page = null, timer = null, polling = false, locked = false, bar = null;

async function tick() {
  if (polling || locked) return;
  polling = true;
  clearTimeout(timer);
  try {
    const state = await request('/api/state?since=' + live.seq);
    if (state.sequence < live.seq) { live.history = []; }
    live.history.push(...state.history);
    live.history.splice(0, Math.max(0, live.history.length - 300));
    live.seq = state.sequence;
    const named = live.state && live.state.info;
    live.state = state;
    if (!named && state.info && page) nav();
    header();
    if (page && page.update && state.metrics) page.update(state.metrics, state);
  } catch (e) {
    if (e instanceof Unauthorised) return;
    live.state = null;
    header(T('Панель на этом компьютере не отвечает', 'The panel on this computer is not answering'));
  } finally {
    polling = false;
  }
  timer = setTimeout(tick, document.hidden ? 8000 : 2000);
}

// Buttons stay the same elements between polls, so focus and clicks survive.
function buildHeader() {
  bar = {
    dot: h('span.dot'), link: h('span'), power: h('span.muted'), latency: h('span.muted'), uptime: h('span.muted'), error: h('span.muted.mono'),
    admin: h('button', {
      onclick: async () => {
        if (live.state && live.state.admin) { await request('/api/lock', {}); tick(); } else unlock();
      },
    }),
    out: h('button', { onclick: async () => { await post('/api/logout', {}); signin(); } }, T('Выйти', 'Sign out')),
  };
  fill($('top'), h('span.state', bar.dot, bar.link), bar.power, bar.latency, bar.uptime, bar.error, h('span.grow'), bar.admin,
    h('button', { onclick: () => { lang = lang === 'ru' ? 'en' : 'ru'; store.set('lang', lang); bar = null; route(); header(); }, 'aria-label': 'Language' }, lang === 'ru' ? 'EN' : 'RU'),
    h('button', { onclick: theme }, T('Тема', 'Theme')), bar.out);
}

function header(problem) {
  if (!bar) buildHeader();
  const s = live.state, m = s && s.metrics, ok = s && s.connected;
  bar.dot.className = 'dot ' + (ok ? 'good' : 'bad');
  bar.link.textContent = ok ? T(`На связи по ${s.target}`, `Connected over ${s.target}`) : problem || T('Телефон не отвечает, переподключаюсь', 'Phone not answering, reconnecting');
  bar.latency.textContent = ok && s.latency != null ? s.latency + T(' мс', ' ms') : '';
  bar.uptime.textContent = m ? T('Работает ', 'Up ') + duration(m.uptime) : '';
  bar.power.textContent = m && m.battery ? (cabled(m) ? T('От кабеля, ', 'On the cable, ') : T('От батареи, ', 'On battery, ')) + m.battery.capacity + ' %' : '';
  bar.error.textContent = !ok && s && s.error ? s.error.slice(0, 140) : '';
  bar.out.hidden = !(s && s.auth);
  bar.admin.className = s && s.admin ? 'primary' : '';
  bar.admin.textContent = s && s.admin ? T(`Админ ${Math.ceil(s.admin / 60)} мин, закрыть`, `Admin ${Math.ceil(s.admin / 60)} min, lock`) : T('Открыть права админа', 'Unlock admin');
}

function theme() {
  const dark = document.documentElement.dataset.theme
    ? document.documentElement.dataset.theme === 'dark'
    : matchMedia('(prefers-color-scheme: dark)').matches;
  document.documentElement.dataset.theme = dark ? 'light' : 'dark';
  store.set('theme', document.documentElement.dataset.theme);
}

let watcher = null;

function signin() {
  locked = true;
  clearTimeout(timer);
  clearInterval(watcher);
  if (page && page.leave) page.leave();
  page = null; bar = null;
  session.clear();
  forgetAlbum();
  document.querySelectorAll('dialog').forEach(d => d.remove());
  fill($('top')); fill($('nav'));
  const box = h('div.panel.signin');
  fill($('page'), box);
  let shown = '';
  // Rebuilt only when the situation changes, so typing is never interrupted.
  const show = s => {
    const kind = !s.connected ? 'offline' : !s.configured ? 'unset' : s.locked ? 'locked' : 'pin';
    if (kind === shown) return;
    shown = kind;
    if (kind === 'offline') {
      fill(box, h('h1', T('Вход в панель', 'Sign in')), h('p.muted', T('Телефон не отвечает. Поле для PIN появится, как только он вернётся.', 'The phone is not answering. The PIN field appears as soon as it is back.')));
    } else if (kind === 'unset') {
      fill(box, h('h1', T('PIN не задан', 'No PIN yet')), h('p', T('Зайди на телефон по SSH и выполни:', 'Sign in to the phone over SSH and run:')), h('pre.mono', '~/.config/phone-panel/set-pin'));
    } else if (kind === 'locked') {
      fill(box, h('h1', T('Панель заблокирована', 'The panel is locked')),
        h('p', T('PIN три раза введён неверно. Блокировка снимается только на самом телефоне: зайди по SSH паролем или ключом и выполни:', 'The PIN was wrong three times. Only the phone itself can lift the lock: sign in over SSH with the password or a key and run:')),
        h('pre.mono', 'rm ~/.config/phone-panel/locked'),
        h('p.muted', T('Забыт PIN? Эта команда задаст новый и снимет блокировку:', 'Forgot the PIN? This sets a new one and lifts the lock:')),
        h('pre.mono', '~/.config/phone-panel/set-pin'));
    } else {
      const input = h('input', { type: 'password', maxlength: 8, autocomplete: 'current-password', 'aria-label': 'PIN', placeholder: T('PIN, 8 символов', 'PIN, 8 characters') });
      const note = h('p', { role: 'alert' }, s.left < 3 ? T(`Осталось попыток: ${s.left}`, `Tries left: ${s.left}`) : '');
      const enter = h('button.primary', T('Войти', 'Sign in'));
      fill(box, h('form', { onsubmit: async e => {
        e.preventDefault();
        if (input.value.length !== 8) { note.textContent = T('PIN состоит из 8 символов', 'The PIN is 8 characters'); return; }
        enter.disabled = true;
        const { status, data } = await post('/api/login', { pin: input.value });
        enter.disabled = false;
        input.value = '';
        if (status === 200) {
          session.set(data.token);
          clearInterval(watcher);
          locked = false;
          await tick();
          route();
        } else if (data.locked) { shown = ''; show({ connected: true, configured: true, locked: true }); }
        else note.textContent = status === 403 ? T(`Неверный PIN. Осталось попыток: ${data.left}`, `Wrong PIN. Tries left: ${data.left}`) : data.error;
      } }, h('h1', T('Вход в панель', 'Sign in')), input, note, enter));
      input.focus();
    }
  };
  const look = async () => {
    try { show(await (await fetch('/api/auth')).json()); } catch (e) { show({ connected: false }); }
  };
  look();
  watcher = setInterval(look, 3000);
}

// -- pages --------------------------------------------------------------------

const head = (title, text) => h('div.pagehead', h('h1', title), text && h('p', text));
const panel = (title, ...body) => h('section.panel', title && h('h2', title), ...body);
const table = (columns, rows) => h('div.tablebox', h('table',
  h('thead', h('tr', columns.map(c => h('th', { class: c.num ? 'num' : '' }, c.label ?? c)))),
  h('tbody', rows)));
const facts = pairs => h('dl', pairs.filter(Boolean).map(([k, v]) => [h('dt', k), h('dd', v)]));
const loading = () => h('p.muted', T('Читаю с телефона…', 'Reading from the phone…'));

const PAGES = {};

const NOTICE = e => {
  if (lang !== 'ru') return e.text;
  const over = { unreachable: 'Телефон снова отвечает', battery: 'С зарядом снова порядок', hot: 'Телефон остыл', services: 'Упавших служб больше нет', locked: 'Панель разблокирована' };
  const raised = {
    unreachable: () => 'Телефон не отвечает',
    battery: () => `Заряд ${(/(\d+)%/.exec(e.text) || [])[1]} %, кабеля нет`,
    hot: () => `Телефон горячий: ${(/(\d+) °C/.exec(e.text) || [])[1]} °C`,
    services: () => 'Службы с ошибкой: ' + e.text.split(': ')[1],
    locked: () => 'Панель заблокирована после неверных PIN',
  };
  return e.raised ? (raised[e.kind] ? raised[e.kind]() : e.text) : over[e.kind] || e.text;
};

PAGES.overview = root => {
  const phone = xray();
  const vital = (name, series, options, read) => {
    const value = h('div.value', '–'), note = h('div.muted', ''), chart = spark(series, options);
    const node = h('div.vital', h('div', h('div.muted', name), value, note),
      h('div', chart, series.length > 1 && h('div.legend', series.map(s => h('span', h('i', { style: `background:var(${s.color})` }), s.name)))));
    node.refresh = m => { const [v, unit, sub] = read(m); fill(value, v, unit && h('small', unit)); note.textContent = sub; chart.draw(); };
    return node;
  };
  const vitals = [
    vital(T('Процессор', 'Processor'), [{ key: 'cpu', name: T('Загрузка', 'Load'), color: '--s1' }], { max: 100, format: v => v.toFixed(1) + ' %' },
      m => [Math.round(m.cpu[0]), '%', T('очередь ', 'load ') + m.load.map(v => v.toFixed(2)).join(' / ')]),
    vital(T('Память', 'Memory'), [{ key: 'mem', name: T('Занято', 'Used'), color: '--s1' }], { max: 100, format: v => v.toFixed(1) + ' %' },
      m => [bytes(m.mem.total - m.mem.available), '', T('из ', 'of ') + bytes(m.mem.total)]),
    vital(T('Самая горячая точка', 'Hottest spot'), [{ key: 'temp', name: T('Температура', 'Temperature'), color: '--s2' }], { min: 15, max: 80, format: deg },
      m => { const hot = m.thermal.reduce((a, b) => (b[1] > a[1] ? b : a), ['', 0]); return [Math.round(hot[1]), '°C', hot[0].replace('-thermal', '')]; }),
    vital(T('Сеть', 'Network'), [{ key: 'rx', name: T('Приём', 'Down'), color: '--s1' }, { key: 'tx', name: T('Отдача', 'Up'), color: '--s2' }], { format: v => bytes(v) + T('/с', '/s') },
      m => { const all = Object.values(m.net); const rx = all.reduce((a, v) => a + v.rx_rate, 0), tx = all.reduce((a, v) => a + v.tx_rate, 0); return [bytes(rx), T('/с', '/s'), T('отдача ', 'up ') + bytes(tx) + T('/с', '/s')]; }),
    vital(T('Сигнал Wi-Fi', 'Wi-Fi signal'), [{ key: 'wifi', name: T('Сигнал', 'Signal'), color: '--s1' }], { max: 100, format: v => Math.round(v) + ' %' },
      m => [m.wifi ? m.wifi.signal : '–', m.wifi ? '%' : '', m.wifi ? m.wifi.ssid : T('не подключён', 'not connected')]),
  ];
  const alerts = h('ul.alerts'), notices = h('div');
  let told = '';
  const showNotices = n => {
    const key = JSON.stringify([n.events, lang]);
    if (key === told) return;
    told = key;
    fill(notices,
      n.events.length ? h('ul.alerts', n.events.slice(0, 8).map(e => h('li', h('span.dot.' + (e.raised ? 'warn' : 'good')), h('span.muted', when(e.t)), h('span', NOTICE(e))))) : h('p', T('С запуска панели ничего не случилось.', 'Nothing has happened since the panel started.')),
      h('p.muted', { style: 'margin-top:10px' }, n.enabled
        ? T(`Панель проверяет телефон раз в ${n.every} с: заряд ниже ${n.battery_low} % без кабеля, нагрев от ${n.hot} °C, пропажа со связи, упавшие службы, блокировка. Уведомления пока пишутся только сюда и в журнал панели.`,
          `The panel checks every ${n.every} s: below ${n.battery_low} % without the cable, ${n.hot} °C and above, no answer, failed services, lock. Notices go only here and to the panel’s log for now.`)
        : T('Фоновые проверки выключены в настройках панели.', 'Background checks are off in the panel’s config.')));
  };
  const find = h('button', { onclick: async () => {
    find.disabled = true;
    toast(T('Подаю сигнал на телефоне…', 'Signalling on the phone…'));
    const r = await act('find_phone', {});
    find.disabled = false;
    if (r) toast(!r.sound ? T('Телефон не смог проиграть звук', 'The phone could not play the sound') : r.light ? T('Телефон сыграл звук и помигал вспышкой', 'The phone played a sound and blinked the flash') : T('Телефон сыграл звук. Вспышка мигает только с правами админа.', 'The phone played a sound. The flash blinks only with admin rights.'), !r.sound);
  } }, T('Найти телефон', 'Find the phone'));
  const mode = h('p.muted', { 'aria-live': 'polite' });
  let modeNow = '';
  const showMode = m => {
    const key = JSON.stringify(m || null);
    if (key === modeNow) return;
    modeNow = key;
    fill(mode, m && m.installed && [T('Режим: ', 'Mode: '), h('a', { href: '#system' }, modeName(m.chosen).toLowerCase()),
      m.chosen !== m.applied && T(', ждёт зарядное', ', waits for the charger')]);
  };
  fill(root, h('div.row.spread.pagehead', h('div', h('h1', T('Обзор', 'Overview')), mode), find),
    h('div.overview',
      h('section.panel.xray', phone,
        h('div.scale', '25 °C', h('i'), '85 °C'),
        h('p.muted', { style: 'font-size:12px;margin-top:6px' }, T('Схема, не в масштабе. Наведите на блок.', 'Schematic, not to scale. Hover a block.'))),
      h('div.stack', panel(T('Что требует внимания', 'Needs attention'), alerts), panel(null, vitals), panel(T('Уведомления', 'Notices'), notices))));
  return {
    update(m, state) {
      phone.update(m);
      const rules = state && state.notify;
      if (rules) showNotices(rules);
      vitals.forEach(v => v.refresh(m));
      showMode(m.mode);
      const list = [];
      const add = (level, text) => list.push(h('li', h('span.dot.' + level), h('span', text)));
      const low = rules ? rules.battery_low : 20;
      if (m.battery && !cabled(m) && m.battery.capacity <= low) add('bad', T(`Заряд ${m.battery.capacity} %, кабеля нет: поставь на зарядку`, `Battery at ${m.battery.capacity} % and no cable: plug it in`));
      const hot = Math.max(...m.thermal.map(z => z[1]));
      if (hot >= 80) add('bad', T(`Перегрев: ${Math.round(hot)} °C`, `Overheating: ${Math.round(hot)} °C`));
      else if (hot >= 65) add('warn', T(`Телефон горячий: ${Math.round(hot)} °C`, `The phone is hot: ${Math.round(hot)} °C`));
      if (m.failed.length) add('bad', T('Службы с ошибкой: ', 'Failed services: ') + m.failed.join(', '));
      if (m.sxmo && !m.nosuspend) add('serious', T('Сон не выключен: телефон уснёт через пару минут без связи', 'Auto-suspend is on: the phone will sleep after a couple of idle minutes'));
      if (m.disk.used / m.disk.total > .85) add('warn', T('Диск заполнен больше чем на 85 %', 'Disk is more than 85 % full'));
      if (m.mem.available / m.mem.total < .1) add('warn', T('Свободной памяти меньше 10 %', 'Less than 10 % of memory is free'));
      if (m.battery && m.battery.design && m.battery.full / m.battery.design < .8) add('warn', T('Батарея сильно изношена', 'The battery is badly worn'));
      if (m.battery && m.battery.temp >= 42) add('bad', T('Батарея греется, проверьте, не вздулась ли она', 'The battery is warm, check that it is not swelling'));
      if (m.remoteproc.some(r => r[1] !== 'running')) add('warn', T('Один из сопроцессоров остановлен', 'A coprocessor is stopped'));
      fill(alerts, list.length ? list : h('li', h('span.dot.good'), h('span', T('Всё в порядке', 'All good'))));
    },
  };
};

PAGES.hardware = root => {
  const clusters = [0, 1].map(() => h('div.cores'));
  const zones = h('div.tiles'), battery = h('div'), chargers = h('div'), proc = h('div'), lights = h('div.stack', loading()), parts = h('div', loading());
  fill(root, head(T('Железо', 'Hardware')),
    h('div.columns',
      panel(T('Ядра процессора', 'CPU cores'),
        h('p.muted', T('Энергоэффективные', 'Efficiency cores')), clusters[0],
        h('p.muted', { style: 'margin-top:14px' }, T('Производительные', 'Performance cores')), clusters[1]),
      panel(T('Батарея и питание', 'Battery and power'), battery, h('div', { style: 'margin-top:14px' }, chargers)),
      panel(T('Датчики температуры', 'Temperature sensors'), zones),
      h('div.stack',
        panel(T('Включать по необходимости', 'Switched on when needed'), parts),
        panel(T('Свет и подсветка', 'Lights'), lights),
        panel(T('Сопроцессоры', 'Coprocessors'), proc))));
  const partWords = {
    usb: ['USB', T('Доступ к телефону по кабелю.', 'Reaching the phone over the cable.')],
    touch: [T('Сенсор экрана', 'Touch sensor'), T('Экран разбит, сенсор нужен только с новым.', 'The screen is broken, only a new one needs it.')],
    bluetooth: ['Bluetooth', T('Беспроводные наушники и датчики.', 'Wireless headphones and sensors.')],
    nfc: ['NFC', T('Метки и карты вплотную к телефону.', 'Tags and cards held to the phone.')],
  };
  const partWhy = {
    start: T('Пока включён: после запуска USB работает десять минут.', 'On for now: USB works for ten minutes after a start.'),
    wifi: T('Пока включён: нет Wi-Fi, и кабель остаётся единственным входом.', 'On for now: without Wi-Fi the cable is the only way in.'),
    cable: T('Пока включён: по кабелю подключён компьютер.', 'On for now: a computer is connected by cable.'),
  };
  const loadParts = async () => {
    const p = await act('parts', {});
    if (!p) return fill(parts, h('p.muted', T('Не удалось узнать состояние', 'Could not get the state')));
    if (!p.installed) return fill(parts, h('p.muted', T('На телефоне нет программы для этих переключателей', 'The phone has no program for these switches')));
    fill(parts, h('div.stack', p.parts.map(({ id, chosen, now, why }) => {
      const [name, note] = partWords[id] || [id, ''];
      return h('div.row.spread', { style: 'flex-wrap:nowrap' },
        h('div', h('strong', name), ' ', h('span.tag', now ? T('включён', 'on') : T('выключен', 'off')), h('div.muted', partWhy[why] || note)),
        h('button.small', { style: 'flex:none',
          'aria-label': `${chosen ? T('Выключить', 'Turn off') : now ? T('Оставить включённым', 'Keep on') : T('Включить', 'Turn on')}: ${name}`,
          onclick: () => act('part_set', { id, on: !chosen }, `${name}: ${T('выбор сохранён', 'choice kept')}`, loadParts),
        }, chosen ? T('Выключить', 'Turn off') : now ? T('Оставить включённым', 'Keep on') : T('Включить', 'Turn on')));
    })), h('p.muted', { style: 'margin-top:12px' }, T('Выбор сохраняется после перезагрузки и не зависит от режима работы.', 'The choice survives a restart and does not depend on the power mode.')));
  };
  loadParts();
  const loadLights = async () => {
    const k = await act('kernel', {});
    if (!k) return;
    fill(lights, k.lights.map(l => {
      const name = l.kind === 'backlight' ? T('Подсветка экрана', 'Screen backlight') : l.id === 'white:flash' ? T('Белая вспышка', 'White flash') : l.id === 'yellow:flash' ? T('Жёлтая вспышка', 'Yellow flash') : l.id;
      const set = v => act('kernel_set', { kind: l.kind, target: l.id, value: v }, T('Готово', 'Done'), loadLights);
      return h('div.row.spread', h('span', name, h('span.muted', `  ${l.value} / ${l.max}`)),
        l.kind === 'led'
          ? h('button.small', { onclick: () => set(l.value ? 0 : l.max) }, l.value ? T('Погасить', 'Turn off') : T('Зажечь', 'Turn on'))
          : h('input', { type: 'range', min: 0, max: l.max, value: l.value, 'aria-label': name, onchange: e => set(e.target.value) }));
    }));
  };
  loadLights();
  return {
    update(m) {
      clusters.forEach((box, c) => fill(box, [0, 1, 2, 3].map(i => {
        const n = c * 4 + i, used = m.cpu[n + 1] || 0;
        return h('div.core', h('div.bar', h('i', { style: `height:${used}%` })),
          h('div', Math.round(used) + ' %'), h('div.muted', ghz(m.freq[n])), h('div.muted', deg(zone(m, new RegExp(`^cpu${n}-`)))));
      })));
      fill(zones, [...m.thermal].sort((a, b) => b[1] - a[1]).map(([name, t]) =>
        h('div.tile', { style: `border-left-color:${heat(t)}` }, h('b', t.toFixed(1) + ' °C'), h('span', name.replace('-thermal', '')))));
      const b = m.battery;
      fill(battery, b ? facts([
        [T('Заряд', 'Charge'), `${b.capacity} %, ${b.status}`],
        b.full && b.design && [T('Ёмкость', 'Capacity'), `${Math.round(b.full / 1000)} ${T('мА·ч из заводских', 'mAh of factory')} ${Math.round(b.design / 1000)} (${Math.round(b.full / b.design * 100)} %)`],
        [T('Напряжение', 'Voltage'), b.voltage.toFixed(3) + T(' В', ' V')],
        [T('Ток', 'Current'), b.current.toFixed(3) + T(' А', ' A')],
        [T('Температура', 'Temperature'), deg(b.temp)],
        [T('Тип', 'Type'), b.technology],
      ]) : h('p.muted', T('Нет данных', 'No data')));
      fill(chargers, m.chargers.map(c => facts([
        [T('Зарядка', 'Charger'), c.online ? T('кабель подключён', 'cable connected') : T('кабеля нет', 'no cable')],
        [T('Лимит тока', 'Current limit'), c.current_max.toFixed(2) + T(' А', ' A')],
        [T('Тип порта', 'Port type'), c.usb_type],
      ])));
      fill(proc, facts(m.remoteproc.map(([name, state]) => [
        ({ slpi: T('Датчики', 'Sensors'), adsp: T('Звук', 'Audio'), cdsp: T('Вычисления', 'Compute') })[name] || T('Модем и Wi-Fi', 'Modem and Wi-Fi'),
        h('span.state', h('span.dot.' + (state === 'running' ? 'good' : 'bad')), state)])));
    },
  };
};

PAGES.network = root => {
  const devices = h('div', loading()), saved = h('div'), found = h('div'), ports = h('div');
  const scanButton = h('button.primary', T('Найти сети', 'Scan for networks'));
  const load = async () => {
    const n = await act('network', {});
    if (!n) return;
    fill(devices, n.devices.map(d => h('div', { style: 'margin-bottom:16px' },
      h('p', h('strong', d.device), ' ', h('span.tag', (d.state || '').replace(/^\d+ \((.*)\)$/, '$1'))),
      facts([
        d.connection && [T('Подключение', 'Connection'), d.connection],
        d.addresses.length && [T('Адрес', 'Address'), d.addresses.join(', ')],
        d.gateway && [T('Шлюз', 'Gateway'), d.gateway],
        d.dns.length && ['DNS', d.dns.join(', ')],
        d.mac && ['MAC', d.mac],
      ]))));
    fill(saved,
      h('div.row.spread', { style: 'margin-bottom:10px' }, h('span', 'Wi-Fi ' + (n.radio ? T('включён', 'is on') : T('выключен', 'is off'))),
        h('button.small', { onclick: () => act('wifi_radio', { on: !n.radio }, T('Готово', 'Done'), load) }, n.radio ? T('Выключить', 'Turn off') : T('Включить', 'Turn on'))),
      table([T('Сохранённая сеть', 'Saved network'), ''], n.saved.map(c => h('tr',
        h('td', c.name, ' ', c.active && h('span.tag', T('сейчас', 'current'))),
        h('td.actions', h('button.small.danger', { onclick: () => act('wifi_forget', { name: c.name }, T('Сеть забыта', 'Network forgotten'), load) }, T('Забыть', 'Forget')))))));
    fill(ports, table([T('Протокол', 'Protocol'), T('Адрес', 'Address'), T('Программа', 'Program')],
      n.ports.map(p => h('tr', h('td', p.proto), h('td.mono', p.address), h('td', p.process || h('span.muted', T('видно с правами админа', 'needs admin rights')))))));
  };
  scanButton.onclick = async () => {
    scanButton.disabled = true;
    fill(found, loading());
    const list = await act('wifi_scan', {});
    scanButton.disabled = false;
    fill(found, list && table([T('Сеть', 'Network'), { label: T('Сигнал', 'Signal') }, T('Защита', 'Security'), { label: T('Канал', 'Channel'), num: true }, ''],
      list.map(w => h('tr', h('td', w.ssid, ' ', w.active && h('span.tag', T('сейчас', 'current'))),
        h('td', h('div.meter', { style: 'width:90px', title: w.signal + ' %' }, h('i', { style: `width:${w.signal}%` }))),
        h('td', w.security || T('открытая', 'open')), h('td.num', w.channel),
        h('td.actions', !w.active && h('button.small', { onclick: () => join(w) }, T('Подключить', 'Join')))))));
  };
  const join = async w => {
    let password = '';
    if (w.security) {
      password = await askText(w.ssid, T('Пароль сети. Он уйдёт на телефон и сохранится там.', 'Network password. It is sent to the phone and saved there.'), 'password', T('Подключить', 'Join'));
      if (!password) return;
    }
    act('wifi_connect', { ssid: w.ssid, password }, T('Подключено', 'Connected'), load);
  };
  fill(root, head(T('Сеть', 'Network')),
    h('div.columns',
      panel(T('Интерфейсы', 'Interfaces'), devices),
      h('div.stack', panel('Wi-Fi', saved, h('div', { style: 'margin:14px 0' }, scanButton), found), panel(T('Открытые порты', 'Listening ports'), ports))));
  load();
};

// -- mobile network -----------------------------------------------------------

// What the phone refuses about the SIM, in the reader's language.
const mobileSays = message => {
  const tries = /^the SIM did not accept the PIN, tries left: (\d+)$/.exec(message);
  if (tries) return T(`SIM не приняла PIN. Осталось попыток: ${tries[1]}`, message);
  const back = /^could not connect, the settings are back as they were: ([\s\S]*)$/.exec(message);
  if (back) return T('Подключиться не получилось, настройки вернулись как были. Ответ телефона: ', 'Could not connect, the settings are back as they were. The phone says: ') + back[1];
  const known = {
    'no modem': T('Модема не видно', 'No modem is seen'),
    'the mobile profile is missing': T('На телефоне нет профиля mobile', 'The phone has no “mobile” profile'),
    'a change is already waiting to be confirmed': T('Прошлое изменение ещё ждёт подтверждения', 'A change is still waiting to be confirmed'),
    'too late: the previous settings are already back': T('Поздно: прежние настройки уже вернулись', 'Too late: the previous settings are already back'),
    'first needs the SIM internet up': T('Сначала интернет через SIM должен подключиться: выбери «резерв» и дождись подключения', 'The SIM internet has to be up first: choose “reserve” and wait for it'),
    'mobile internet is switched off': T('Интернет через SIM выключен', 'Internet over the SIM is switched off'),
    'NetworkManager did not take the change': T('NetworkManager не принял изменение', message),
    'bad APN': T('APN: латинские буквы, цифры, точка, дефис и подчёркивание, первой буква или цифра', 'APN: letters, digits, dots, dashes and underscores, starting with a letter or digit'),
    'bad user name or password': T('Имя и пароль: до 64 знаков, не начинаются с дефиса', 'User name and password: up to 64 characters, not starting with a dash'),
    'a PIN is 4 to 8 digits': T('PIN состоит из 4–8 цифр', message),
    'the SIM did not accept the PIN': T('SIM не приняла PIN', message),
    'no answer about the PIN, look at the tries left before another one': T('Ответа про PIN нет. Прежде чем вводить снова, посмотри, сколько осталось попыток', message),
    'the SIM is not waiting for a PIN': T('SIM сейчас не ждёт PIN', message),
    'the network can be chosen only with a working SIM': T('Тип сети можно выбрать, только когда SIM вставлена и разблокирована', message),
  };
  return known[message] || (message.startsWith('no way back: ') ? T('Изменение не сделано: не было бы пути назад. ', 'Nothing was changed, there would be no way back. ') + message.slice(13) : message);
};

PAGES.mobile = root => {
  const status = h('div', loading()), card = h('div'), internet = h('div'), apn = h('div'), modem = h('div'), numbers = h('div');
  let gone = false, reading = false, asking = false, turn = 0;
  const drawn = new Map();
  // A part is drawn again only when what it shows has changed: a reading never wipes what is being typed.
  const draw = (box, shows, what) => {
    const key = JSON.stringify(shows);
    if (drawn.get(box) === key) return;
    drawn.set(box, key);
    fill(box, what());
  };
  const check = checked => { const box = h('input', { type: 'checkbox' }); box.checked = checked; return box; };

  function keep(seconds) {
    if (asking) return;
    asking = true;
    keepOrRevert(seconds, {
      title: T('Оставить так?', 'Keep it like this?'),
      hint: T('При «Оставить» панель заново зайдёт на телефон и проверит, что до него можно достучаться. Если связь пропала, ничего не делай: телефон вернёт всё сам.',
        '“Keep” first makes the panel sign in anew, to see the phone can still be reached. If the link is gone, do nothing: the phone puts it all back by itself.'),
      keep: 'mobile_confirm', revert: 'mobile_revert',
      after: () => { asking = false; turn++; drawn.delete(internet); drawn.delete(modem); load(); },
    });
  }
  // A risky change comes back with the seconds left to keep it.
  async function change(button, method, params, message) {
    button.disabled = true;
    const r = await act(method, params);
    button.disabled = false;
    if (gone) return r;
    // a reading asked before the change says nothing about it
    turn++;
    drawn.delete(internet);
    drawn.delete(modem);
    if (r && r.problem) toast(T('Сохранено, но подключиться не получилось: ', 'Saved, but it did not connect: ') + r.problem, true);
    else if (r && r.pending != null) keep(r.pending);
    else if (r) toast(message);
    load();
    return r;
  }

  const says = s => ({
    'no-modem': ['.bad', T('Модема не видно', 'No modem is seen'), T('Так бывает около минуты после смены слота. Если не проходит, перезагрузи телефон.', 'This lasts about a minute after a change of slots. If it stays, reboot the phone.')],
    'no-sim': ['', T('SIM-карты нет', 'No SIM card'), T('Это обычное состояние. Вставь SIM в лоток; если телефон не увидит её за минуту, выбери другой слот или перезагрузи телефон.', 'An ordinary state. Put a SIM in the tray; if the phone does not see it within a minute, choose the other slot or reboot the phone.')],
    'sim-error': ['.bad', T('SIM-карта не читается', 'The SIM cannot be read'), T('Переставь карту и проверь её в другом телефоне.', 'Seat the card again and try it in another phone.')],
    pin: ['.warn', T('SIM ждёт PIN-код', 'The SIM wants its PIN'), T('Телефон PIN не запоминает и после перезагрузки спросит снова, а до того интернета по SIM нет. Для резерва лучше отключить запрос PIN в другом телефоне.',
      'The phone does not keep the PIN and will ask again after a reboot; until then there is no internet over the SIM. For a reserve, better switch the PIN request off in another phone.')],
    puk: ['.bad', T('SIM заблокирована, нужен PUK', 'The SIM is blocked and wants its PUK'), T('PUK есть на держателе карты или у оператора. Введи его в обычном телефоне, панель PUK не принимает.', 'The PUK is on the card’s holder or with the operator. Enter it in an ordinary phone, the panel does not take it.')],
    locked: ['.bad', T('Карта или модем заблокированы другим кодом', 'The card or modem is locked with another code'), T('С панели такой код не ввести.', 'The panel cannot enter such a code.')],
    off: ['', T('Радио модема выключено', 'The modem’s radio is off'), ''],
    starting: ['.warn', T('Модем включается', 'The modem is starting'), ''],
    searching: ['.warn', T('Ищет сеть', 'Searching for a network'), T('Если долго: слабый сигнал или карта не активирована.', 'If it takes long: weak signal, or the card is not activated.')],
    refused: ['.bad', T('Сеть не принимает эту SIM', 'The network refuses this SIM'), T('Проверь, активна ли карта и оплачен ли тариф.', 'See that the card is active and paid for.') + (s.rejected ? T(' Причина от сети: ', ' The network’s reason: ') + s.rejected : '')],
    home: ['.good', T('В домашней сети', 'Registered at home'), ''],
    roaming: ['.warn', T('В роуминге', 'Roaming'), s.profile && !s.profile.roaming ? T('Интернет в роуминге запрещён настройкой и не подключится.', 'Internet while roaming is not allowed by the setting and will not connect.') : T('Интернет в роуминге может стоить дорого.', 'Internet while roaming can be expensive.')],
    failed: ['.bad', T('Модем не работает', 'The modem has failed'), T('Перезагрузи телефон.', 'Reboot the phone.')],
  })[s.phase];

  const showStatus = s => {
    const [dot, title, hint] = says(s), link = s.link;
    fill(status,
      h('h2', h('span.state', h('span.dot' + dot), title)), hint && h('p.muted', hint),
      facts([
        [T('Интернет телефона сейчас идёт', 'The phone’s internet goes'), ({ wifi: T('через Wi-Fi', 'over Wi-Fi'), sim: T('через SIM', 'over the SIM'), usb: T('через USB-кабель', 'over the USB cable'), other: T('другим путём (VPN или другой интерфейс)', 'another way (a VPN or another interface)') })[s.through] || T('никак: сети нет', 'nowhere: there is no network')],
        [T('Интернет через SIM', 'Internet over the SIM'), link.up ? T('подключён', 'up') : T('не подключён', 'not up')],
        s.operator && [T('Оператор', 'Operator'), s.operator],
        s.generation && [T('Сеть', 'Network'), s.generation],
        s.signal != null && [T('Сигнал', 'Signal'), h('div.row', h('div.meter', { style: 'width:120px' }, h('i', { style: `width:${s.signal}%` })), s.signal + ' %')],
        link.addresses.length && [T('Адрес', 'Address'), link.addresses.join(', ')],
        link.since && [T('Подключён с', 'Up since'), when(link.since)],
        link.rx != null && [T('Трафик этого подключения', 'Traffic of this connection'), T('принято ', 'down ') + bytes(link.rx) + T(', отдано ', ', up ') + bytes(link.tx || 0)],
        link.error && [T('Почему не подключился', 'Why it did not connect'), link.error],
      ]));
  };

  const pinForm = s => {
    if (s.phase !== 'pin') return null;
    const pin = h('input', { type: 'password', inputmode: 'numeric', maxlength: 8, autocomplete: 'off', 'aria-label': 'PIN', placeholder: 'PIN' });
    const send = h('button.primary', T('Ввести PIN', 'Send the PIN'));
    return h('form', { style: 'margin-top:14px', onsubmit: e => {
      e.preventDefault();
      const value = pin.value;
      pin.value = '';
      if (value) change(send, 'mobile_pin', { pin: value }, T('PIN принят', 'The PIN was accepted'));
    } }, h('p', s.tries != null ? T(`Осталось попыток: ${s.tries}. После последней неудачной понадобится PUK.`, `Tries left: ${s.tries}. After the last wrong one the PUK is needed.`) : T('Сколько попыток осталось, телефон не сказал.', 'The phone did not say how many tries are left.')),
      h('div.row', pin, send));
  };

  const internetForm = s => {
    const p = s.profile;
    if (!p) return [h('p', T('На телефоне нет профиля mobile. Создать его можно в Консоли:', 'The phone has no “mobile” profile. The Console can make it:')), h('pre.mono', 'nmcli connection add type gsm con-name mobile ifname "*" autoconnect no')];
    const names = { off: T('выключен', 'off'), reserve: T('резерв, когда нет Wi-Fi', 'a reserve when there is no Wi-Fi'), first: T('всегда в первую очередь', 'always first') };
    const notes = {
      off: '',
      reserve: T('SIM подключена и ждёт, трафик идёт по ней, когда пропал сам Wi-Fi. Если роутер на связи, а интернета у него нет, перехода может не быть. По мобильной сети телефон никого не впускает: без Wi-Fi панель достанет его только через VPN.',
        'The SIM stays connected and waits; traffic moves to it when the Wi-Fi itself is gone. With a router that is there but has no internet it may not move. Nothing gets in over the mobile network: without Wi-Fi the panel reaches the phone only through a VPN.'),
      first: T('Весь интернет телефона идёт через SIM и расходует тариф. Выбрать можно, когда интернет через SIM уже подключён.', 'All the phone’s internet goes over the SIM and uses up the plan. Can be chosen once the SIM internet is up.'),
    };
    // the reserve is what to offer while it is off
    let chosen = p.internet === 'off' ? 'reserve' : p.internet;
    const radios = Object.keys(names).map(id => {
      const box = h('input', { type: 'radio', name: 'sim-internet', disabled: id === 'first' && !s.link.up, onchange: () => { chosen = id; } });
      box.checked = id === chosen;
      return h('div', { style: 'margin-bottom:8px' }, h('label.check', box, names[id]), h('div.muted', notes[id]));
    });
    const roaming = check(p.internet !== 'off' && p.roaming);
    const save = h('button.primary', T('Сохранить', 'Save'));
    save.onclick = () => change(save, 'mobile_set', { internet: chosen, roaming: roaming.checked }, T('Сохранено', 'Saved'));
    const connect = p.internet !== 'off' && !s.link.up && (s.phase === 'home' || s.phase === 'roaming') && h('button', T('Подключить сейчас', 'Connect now'));
    if (connect) connect.onclick = () => change(connect, 'mobile_connect', {}, T('Подключено', 'Connected'));
    return [h('p', T('Сейчас: ', 'Now: ') + names[p.internet]), radios,
      h('p', { style: 'margin:12px 0' }, h('label.check', roaming, T('разрешить интернет в роуминге', 'allow internet while roaming'))),
      h('div.row', save, connect)];
  };

  const apnForm = p => {
    const name = h('input', { type: 'text', maxlength: 64, autocomplete: 'off', autocapitalize: 'none', spellcheck: 'false', value: p.apn, placeholder: T('APN: сам', 'APN: automatic'), 'aria-label': 'APN' });
    const user = h('input', { type: 'text', maxlength: 64, autocomplete: 'off', autocapitalize: 'none', spellcheck: 'false', value: p.user, placeholder: T('имя', 'user'), 'aria-label': T('Имя пользователя', 'User name') });
    const password = h('input', { type: 'password', maxlength: 64, autocomplete: 'new-password', placeholder: T('пароль', 'password'), 'aria-label': T('Пароль', 'Password') });
    const save = h('button', T('Сохранить', 'Save'));
    return h('form', { onsubmit: async e => {
      e.preventDefault();
      if (await change(save, 'mobile_apn', { apn: name.value.trim(), user: user.value, password: password.value }, T('Сохранено', 'Saved'))) password.value = '';
    } },
      h('p.muted', T('Обычно всё пусто: тогда сеть выбирает сама. Пароль не показывается; пустое поле при заданном имени оставляет сохранённый.', 'Usually all empty: the network then chooses by itself. The password is never shown; left empty beside a user name, the saved one stays.')),
      h('div.row', name, user, password, save));
  };

  const modemForm = s => {
    const power = h('button.small', s.radio ? T('Выключить', 'Turn off') : T('Включить', 'Turn on'));
    power.onclick = () => change(power, 'mobile_radio', { on: !s.radio }, T('Готово', 'Done'));
    const names = { auto: T('автоматически', 'automatic'), '4g': T('только 4G', '4G only'), '3g4g': T('4G или 3G, без 2G', '4G or 3G, no 2G'), '3g': T('только 3G', '3G only'), '2g': T('только 2G', '2G only') };
    const choice = h('select', { 'aria-label': T('Тип сети', 'Network type'), disabled: !['home', 'roaming', 'searching', 'refused', 'off', 'starting'].includes(s.phase) },
      !s.networks.some(n => n.id === s.network) && h('option', { value: '', selected: true }, T('как сейчас', 'as it is')),
      s.networks.map(n => h('option', { value: n.id, selected: n.id === s.network }, names[n.name])));
    choice.onchange = () => choice.value && change(choice, 'mobile_network', { network: choice.value }, T('Готово', 'Done'));
    const slot = s.slots.length > 1 && h('select', { 'aria-label': T('Слот SIM', 'SIM slot') },
      s.slot == null && h('option', { value: '', selected: true }, '?'),
      s.slots.map((full, i) => h('option', { value: i + 1, selected: s.slot === i + 1 }, T(`слот ${i + 1}`, `slot ${i + 1}`) + (full ? T(', карта есть', ', has a card') : T(', карты не видно', ', no card seen')))));
    if (slot) slot.onchange = () => slot.value && change(slot, 'mobile_slot', { slot: slot.value }, T('Готово', 'Done'));
    return [
      h('div.row.spread', h('span', T('Радио модема ', 'The modem’s radio is ') + (s.radio ? T('включено', 'on') : T('выключено', 'off'))), power),
      s.networks.length > 0 && h('label.row', { style: 'margin-top:12px' }, h('span', T('Тип сети', 'Network type')), choice),
      slot && h('label.row', { style: 'margin-top:12px' }, h('span', T('Активный слот', 'Active slot')), slot),
      h('p.muted', { style: 'margin-top:10px' }, T('Wi-Fi работает в том же процессоре, что и модем. Поэтому выключение радио и смена слота сами отменятся, если их не подтвердить.', 'Wi-Fi runs in the same processor as the modem. So switching the radio off and changing the slot undo themselves unless kept.')),
    ];
  };

  const askNumbers = () => {
    const show = h('button', T('Показать номера', 'Show the numbers'));
    show.onclick = async () => {
      show.disabled = true;
      const n = await act('mobile_numbers', {});
      show.disabled = false;
      if (!n || gone) return;
      const value = v => h('span.mono', v || '–');
      fill(numbers, facts([['IMEI', value(n.imei)], ['ICCID', value(n.iccid)], ['IMSI', value(n.imsi)], [T('Номер телефона', 'Phone number'), value(n.phone.join(', '))]]),
        h('button', { style: 'margin-top:12px', onclick: () => fill(numbers, askNumbers()) }, T('Скрыть', 'Hide')));
    };
    return [h('p.muted', T('IMEI, ICCID, IMSI и номер телефона читаются только по кнопке.', 'IMEI, ICCID, IMSI and the phone number are read only when asked for.')), show];
  };

  function render(s) {
    if (s.pending != null) keep(s.pending);
    showStatus(s);
    draw(card, [s.phase, s.tries], () => pinForm(s));
    draw(internet, [s.profile && [s.profile.internet, s.profile.roaming], s.link.up, s.phase], () => internetForm(s));
    draw(apn, s.profile && [s.profile.apn, s.profile.user], () => s.profile ? apnForm(s.profile) : h('p.muted', T('Нет профиля', 'No profile')));
    draw(modem, [s.radio, s.phase, s.slot, s.slots, s.networks, s.network], () => modemForm(s));
  }

  // one reading at a time, and only while somebody is looking
  async function load() {
    if (reading) return;
    reading = true;
    const mine = turn;
    try {
      const s = await call('mobile');
      if (!gone && mine === turn) render(s);
    } catch (e) {
      if (!gone && !(e instanceof Unauthorised)) fill(status, h('p.bad-text', plain(e.message)));
    } finally {
      reading = false;
    }
  }
  const look = () => { if (!document.hidden) load(); };
  const timer = setInterval(look, 5000);
  document.addEventListener('visibilitychange', look);

  fill(numbers, askNumbers());
  fill(root, head(T('Сотовая связь', 'Mobile network'), T('Интернет через SIM-карту. Изменения требуют прав администратора.', 'Internet over the SIM card. Changes need administrator rights.')),
    h('div.columns',
      h('div.stack', panel(null, status, card), panel(T('Интернет через SIM', 'Internet over the SIM'), internet), panel(T('Номера', 'Numbers'), numbers)),
      h('div.stack', panel(T('Модем', 'Modem'), modem), panel(T('Доступ оператора (APN)', 'Operator access (APN)'), apn))));
  load();
  return {
    leave() {
      gone = true;
      clearInterval(timer);
      document.removeEventListener('visibilitychange', look);
    },
  };
};

PAGES.services = root => {
  let all = [], filter = 'running';
  const box = h('div', loading()), search = h('input', { type: 'search', placeholder: T('Найти службу', 'Find a service'), oninput: () => draw() });
  const tabs = h('div.row');
  const showLog = async unit => {
    const text = await act('unit_log', { unit });
    if (text !== undefined) dialog(unit, h('div', { style: 'max-height:60vh;overflow:auto' }, h('pre.mono', text || T('В журнале пусто', 'No journal entries'))), [{ label: T('Закрыть', 'Close'), value: () => true }], true);
  };
  const button = (row, action, label, danger) => h('button.small' + (danger ? '.danger' : ''), {
    onclick: () => act('service_action', { unit: row.unit, action }, `${row.unit}: ${label.toLowerCase()} ${T('выполнено', 'done')}`, load),
  }, label);
  const draw = () => {
    const q = search.value.toLowerCase();
    const rows = all.filter(r => (r.unit + ' ' + r.description).toLowerCase().includes(q) && (q || filter === 'all' ||
      (filter === 'running' && r.sub === 'running') || (filter === 'failed' && r.active === 'failed') ||
      (filter === 'enabled' && r.enabled === 'enabled') || (filter === 'masked' && r.enabled === 'masked')));
    fill(tabs, [['running', T('Работают', 'Running')], ['enabled', T('В автозапуске', 'Enabled')], ['failed', T('С ошибкой', 'Failed')], ['masked', T('Заблокированы', 'Masked')], ['all', T('Все', 'All')]]
      .map(([key, label]) => h('button.small' + (filter === key ? '.primary' : ''), { onclick: () => { filter = key; draw(); } }, label)));
    fill(box, rows.length ? table([T('Служба', 'Service'), T('Состояние', 'State'), T('Автозапуск', 'At boot'), ''], rows.map(r => h('tr',
      h('td', h('div', r.unit.replace(/\.service$/, ''), ' ', r.protected && h('span.tag', T('держит доступ', 'keeps access'))), h('div.muted', { style: 'font-size:12px' }, r.description)),
      h('td', h('span.state', h('span.dot' + (r.active === 'failed' ? '.bad' : r.active === 'active' ? '.good' : '')), r.sub)),
      h('td.muted', r.enabled || '–'),
      h('td.actions',
        h('button.small', { onclick: () => showLog(r.unit) }, T('Журнал', 'Log')),
        r.active === 'active' ? [button(r, 'restart', T('Перезапуск', 'Restart')), button(r, 'stop', T('Стоп', 'Stop'), true)] : r.enabled !== 'masked' && button(r, 'start', T('Запуск', 'Start')),
        r.enabled === 'enabled' && button(r, 'disable', T('Из автозапуска', 'Disable'), true),
        r.enabled === 'disabled' && button(r, 'enable', T('В автозапуск', 'Enable')),
        r.enabled === 'masked' ? button(r, 'unmask', T('Разблокировать', 'Unmask')) : button(r, 'mask', T('Блок', 'Mask'), true)))))
      : h('p.muted', T('Ничего не найдено', 'Nothing matches')));
  };
  const load = async () => { const list = await act('services', {}); if (list) { all = list; draw(); } };
  fill(root, head(T('Службы', 'Services'), T('Службы с пометкой «держит доступ» нельзя остановить без ввода их имени.', 'Services marked "keeps access" cannot be stopped without typing their name.')),
    panel(null, h('div.toolbar', search, tabs), box));
  load();
};

PAGES.processes = root => {
  let all = [], order = 'cpu', alive = true, touched = 0;
  const box = h('div', loading()), search = h('input', { type: 'search', placeholder: T('Найти процесс', 'Find a process'), oninput: () => draw() });
  const pause = h('input', { type: 'checkbox' });
  box.addEventListener('pointerdown', () => { touched = Date.now(); });
  const signal = async (p, name, label) => {
    if (!await ask(label, h('p', h('strong', `${p.name} (${p.pid})`), h('br'), h('span.muted.mono', p.cmd.slice(0, 120))), label)) return;
    act('process_signal', { pid: p.pid, signal: name }, T('Сигнал отправлен', 'Signal sent'), load);
  };
  const sorter = (key, label) => h('button', { onclick: () => { order = key; draw(); } }, label + (order === key ? ' ↓' : ''));
  const draw = () => {
    const q = search.value.toLowerCase();
    const rows = all.filter(p => (p.cmd + ' ' + p.name + ' ' + p.user).toLowerCase().includes(q)).sort((a, b) => b[order] - a[order]);
    fill(box, table([T('Процесс', 'Process'), T('Пользователь', 'User'), { label: sorter('cpu', 'CPU'), num: true }, { label: sorter('rss', T('Память', 'Memory')), num: true }, ''],
      rows.map(p => h('tr', h('td', h('div', p.name, h('span.muted', '  ' + p.pid), p.panel && [' ', h('span.tag', T('это сама панель', 'the panel itself'))]), h('div.muted.mono', p.cmd.slice(0, 90))), h('td', p.user),
        h('td.num', p.cpu.toFixed(1) + ' %'), h('td.num', bytes(p.rss)),
        h('td.actions', !p.panel && [h('button.small', { onclick: () => signal(p, 'TERM', T('Завершить', 'End')) }, T('Завершить', 'End')), h('button.small.danger', { onclick: () => signal(p, 'KILL', T('Убить', 'Kill')) }, T('Убить', 'Kill'))])))));
  };
  const load = async () => {
    try { all = await call('processes'); draw(); } catch (e) { fill(box, h('p.muted', e.message)); }
  };
  const loop = async () => {
    if (!alive) return;
    if (!document.hidden && !pause.checked && !box.matches(':hover') && Date.now() - touched > 8000) await load();
    setTimeout(loop, 3000);
  };
  fill(root, head(T('Процессы', 'Processes'), T('Список обновляется сам и замирает под курсором и после касания. CPU: доля одного ядра.', 'The list refreshes itself and holds still under the pointer or after a touch. CPU is a share of one core.')),
    panel(null, h('div.toolbar', search, h('label.check', pause, T('Не обновлять', 'Freeze'))), box));
  load().then(() => setTimeout(loop, 3000));
  return { leave() { alive = false; } };
};

PAGES.ssh = root => {
  const settings = h('div.stack'), keys = h('div', loading()), live_ = h('div'), history_ = h('div');
  const OPTIONS = {
    password_login: [T('Вход по паролю', 'Password sign-in'), { yes: T('разрешён', 'allowed'), no: T('запрещён, только ключ', 'off, keys only') }],
    root_login: [T('Вход под root', 'Root sign-in'), { no: T('запрещён', 'off'), 'prohibit-password': T('только по ключу', 'keys only') }],
    max_auth_tries: [T('Попыток пароля за подключение', 'Tries per connection'), {}],
    idle_check: [T('Проверять молчащие подключения', 'Probe idle connections'), { 0: T('нет', 'no'), 60: T('раз в минуту', 'every minute'), 300: T('раз в 5 минут', 'every 5 minutes') }],
    forwarding: [T('Проброс портов через телефон', 'Port forwarding through the phone'), { yes: T('разрешён', 'allowed'), no: T('запрещён', 'off') }],
  };
  const askKeep = seconds => keepOrRevert(seconds, {
    title: T('Оставить новые настройки SSH?', 'Keep the new SSH settings?'),
    hint: T('Сначала открой новое SSH-подключение и проверь, что сам можешь войти. Вход панели проверится автоматически.', 'First open a new SSH connection and check that you can still get in. The panel’s own sign-in is checked automatically.'),
    keep: 'ssh_confirm', revert: 'ssh_revert', after: () => loadSettings(),
  });
  const apply = async params => {
    const r = await act('ssh_apply', params);
    if (r) askKeep(r.pending); else loadSettings();
  };
  const closed = () => fill(settings, h('p.muted', T('Настройки сервера SSH читаются и меняются с правами администратора.', 'Reading and changing the SSH server settings needs administrator rights.')),
    h('div.row', h('button.primary', { onclick: () => loadSettings() }, T('Показать настройки', 'Show the settings'))));
  const loadSettings = async () => {
    const s = await act('ssh_settings', {});
    if (!s) return closed();
    const picks = {};
    fill(settings, Object.entries(OPTIONS).map(([key, [label, words]]) => {
      const now = s.current[key], values = s.options[key].includes(now) ? s.options[key] : [now, ...s.options[key]];
      picks[key] = h('select', { 'aria-label': label }, values.map(v => h('option', { value: v, selected: v === now }, words[v] || v)));
      return h('div.row.spread', h('span', label), picks[key]);
    }),
    h('p.muted', T(`Порт ${s.ports.join(', ')}. Здесь он не меняется: файрвол телефона открывает только 22.`, `Port ${s.ports.join(', ')}. It is not changed here: the phone’s firewall opens only 22.`)),
    h('div.row',
      h('button.primary', { onclick: () => {
        const changed = Object.fromEntries(Object.entries(picks).filter(([k, el]) => el.value !== s.current[k]).map(([k, el]) => [k, el.value]));
        if (!Object.keys(changed).length) return toast(T('Ничего не изменено', 'Nothing changed'));
        apply({ settings: changed });
      } }, T('Применить', 'Apply')),
      s.custom && h('button', { onclick: () => apply({ reset: true }) }, T('Вернуть по умолчанию', 'Restore defaults'))));
    if (s.pending != null) askKeep(s.pending);
  };
  const loadInfo = async () => {
    const i = await act('ssh_info', {});
    if (!i) return;
    fill(keys, table([T('Ключ', 'Key'), T('Тип', 'Type'), T('Отпечаток', 'Fingerprint'), ''], i.keys.map(k => h('tr',
      h('td', k.comment || T('без подписи', 'no comment'), k.panel && [' ', h('span.tag', T('ключ панели', 'the panel’s key'))]),
      h('td.muted', k.type.replace('ssh-', '')), h('td.mono.muted.wrap', k.id),
      h('td.actions', !k.panel && h('button.small.danger', { onclick: () => act('ssh_key_remove', { id: k.id, label: k.comment || k.id }, T('Ключ удалён', 'Key removed'), loadInfo) }, T('Удалить', 'Remove')))))));
    fill(live_, i.sessions.length ? table([T('Откуда', 'From'), T('Пользователь', 'User'), T('С какого времени', 'Since'), ''], i.sessions.map(s => h('tr',
      h('td', s.address, s.panel && [' ', h('span.tag', T('панель', 'panel'))]), h('td', s.user), h('td.muted', s.since),
      h('td.actions', !s.panel && h('button.small.danger', { onclick: () => act('ssh_disconnect', { id: s.id, label: s.address }, T('Сеанс закрыт', 'Session closed'), loadInfo) }, T('Отключить', 'Disconnect'))))))
      : h('p.muted', T('Никого', 'Nobody')));
    fill(history_, i.sign_ins.length ? h('div', { style: 'max-height:360px;overflow:auto' }, table([T('Когда', 'When'), T('Итог', 'Result'), T('Пользователь', 'User'), T('Откуда', 'From'), T('Чем', 'With')], i.sign_ins.map(r => h('tr',
      h('td.muted', new Date(r.t).toLocaleString(lang, { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', second: '2-digit' })),
      h('td', h('span.state', h('span.dot.' + (r.ok ? 'good' : 'bad')), r.ok ? T('вошёл', 'in') : T('отказ', 'refused'))),
      h('td', r.user), h('td', r.address), h('td.muted', r.method === 'publickey' ? T('ключ ', 'key ') + r.key : r.method ? T('пароль', 'password') : ''))))) : h('p.muted', T('С загрузки телефона входов не было', 'No sign-ins since the phone started')));
  };
  const newKey = h('textarea', { rows: 3, placeholder: 'ssh-ed25519 AAAA… user@computer', 'aria-label': T('Открытый ключ', 'Public key') });
  const first = h('input', { type: 'password', autocomplete: 'new-password', placeholder: T('Новый пароль', 'New password'), 'aria-label': T('Новый пароль', 'New password') });
  const again = h('input', { type: 'password', autocomplete: 'new-password', placeholder: T('Ещё раз', 'Repeat'), 'aria-label': T('Ещё раз', 'Repeat') });
  fill(root, head('SSH', T('Кто и как может подключаться к самому телефону.', 'Who can connect to the phone itself, and how.')),
    h('div.stack',
      h('div.columns',
        panel(T('Настройки входа', 'Sign-in settings'), settings),
        panel(T('Пароль пользователя телефона', 'The phone user’s password'),
          h('p.muted', T('Им входят по SSH и открывают права админа. Запиши новый, прежде чем менять.', 'It signs in over SSH and unlocks admin rights. Write the new one down before changing it.')),
          h('form.stack', { onsubmit: e => {
            e.preventDefault();
            if (first.value !== again.value) return toast(T('Пароли не совпадают', 'The passwords differ'), true);
            act('set_password', { password: first.value }, T('Пароль изменён', 'Password changed'), () => { first.value = again.value = ''; });
          } }, h('div.row', first, again), h('div.row', h('button', T('Сменить пароль', 'Change password')))))),
      panel(T('Ключи', 'Keys'), keys,
        h('form.stack', { style: 'margin-top:14px', onsubmit: e => { e.preventDefault(); act('ssh_key_add', { key: newKey.value.trim() }, T('Ключ добавлен', 'Key added'), () => { newKey.value = ''; return loadInfo(); }); } },
          newKey, h('div.row', h('button', T('Добавить ключ', 'Add key'))))),
      panel(T('Кто сейчас подключён', 'Connected now'), live_),
      panel(T('Журнал входов', 'Sign-in history'), history_)));
  if (live.state && live.state.admin) loadSettings(); else closed();
  loadInfo();
};

PAGES.console = root => {
  const out = h('div.term.mono', { role: 'log' });
  const input = h('input.mono.grow', { placeholder: T('Команда, например: df -h', 'A command, for example df -h'), autocomplete: 'off', spellcheck: 'false', autocapitalize: 'off', 'aria-label': T('Команда', 'Command') });
  const asRoot = h('input', { type: 'checkbox' });
  const past = JSON.parse(sessionStorage.getItem('panel.commands') || '[]');
  let at = past.length;
  input.addEventListener('keydown', e => {
    if (e.key !== 'ArrowUp' && e.key !== 'ArrowDown') return;
    e.preventDefault();
    at = Math.max(0, Math.min(past.length, at + (e.key === 'ArrowUp' ? -1 : 1)));
    input.value = past[at] || '';
  });
  const run = async () => {
    const command = input.value.trim();
    if (!command) return;
    past.push(command); past.splice(0, past.length - 50); at = past.length;
    sessionStorage.setItem('panel.commands', JSON.stringify(past));
    input.value = '';
    const result = h('div.muted', T('Выполняется…', 'Running…'));
    const entry = h('div', h('div.cmd', (asRoot.checked ? '# ' : '$ ') + command), result);
    out.append(entry); out.scrollTop = out.scrollHeight;
    try {
      const r = await call('run_command', { command, as_root: asRoot.checked });
      result.replaceWith(h('pre', (r.cut ? T('[начало обрезано]\n', '[the beginning is cut]\n') : '') + r.output));
      if (r.running) entry.append(h('div.muted', T('Ещё работает: пакеты меняются, прерывать это нельзя. Телефон закончит сам, итог будет в /var/log/apk.log', 'Still running: packages are being changed, that is never stopped half-way. The phone finishes by itself, the outcome is in /var/log/apk.log')));
      else if (r.timed_out) entry.append(h('div.bad-text', T('Остановлено: команда работала дольше 60 с', 'Stopped: the command ran past 60 s')));
      else if (r.code !== 0) entry.append(h('div.bad-text', T(`Код возврата ${r.code}`, `Exit code ${r.code}`)));
    } catch (e) {
      result.textContent = e.message === 'cancelled' ? T('Отменено', 'Cancelled') : plain(e.message);
    }
    out.scrollTop = out.scrollHeight;
    input.focus();
  };
  fill(root, head(T('Консоль', 'Console'), T('Команда выполняется на телефоне и возвращает вывод. Это не терминал: программы, которые ждут ввода или рисуют весь экран, здесь не работают. Через 60 секунд команда останавливается, кроме установки и удаления пакетов: их телефон доводит до конца сам. Нужны права админа.', 'Runs a command on the phone and shows its output. It is not a terminal: programs that wait for input or draw full screen do not work here. A command is stopped after 60 seconds, except installing and removing packages: the phone finishes those by itself. Needs administrator rights.')),
    panel(null, out, h('form.toolbar', { onsubmit: e => { e.preventDefault(); run(); } }, input, h('label.check', asRoot, T('От имени root', 'As root')), h('button.primary', T('Выполнить', 'Run')))));
  input.focus();
};

PAGES.logs = root => {
  const box = h('div.log.mono', loading());
  const priority = h('select', { 'aria-label': T('Важность', 'Severity') },
    h('option', { value: '' }, T('Все записи', 'Everything')), h('option', { value: '4' }, T('Предупреждения и ошибки', 'Warnings and errors')), h('option', { value: '3' }, T('Только ошибки', 'Errors only')));
  const query = h('input', { type: 'search', placeholder: T('Искать в тексте', 'Search the text') });
  const kernelOnly = h('input', { type: 'checkbox' });
  const load = async () => {
    fill(box, loading());
    const rows = await act('logs', { priority: priority.value, query: query.value, kernel: kernelOnly.checked });
    if (!rows) return;
    fill(box, rows.length ? rows.map(r => h('div.p' + r.p, h('span.muted', new Date(r.t).toLocaleString(lang, { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', second: '2-digit' })), h('span', r.s), h('span', r.m))) : h('p.muted', T('Записей нет', 'No entries')));
    box.scrollTop = box.scrollHeight;
  };
  priority.onchange = load; kernelOnly.onchange = load;
  fill(root, head(T('Журнал', 'Logs'), T('Текущая загрузка, последние 300 подходящих записей.', 'This boot, the last 300 matching entries.')),
    panel(null, h('form.toolbar', { onsubmit: e => { e.preventDefault(); load(); } }, priority, query, h('label.check', kernelOnly, T('Только ядро', 'Kernel only')), h('button.primary', T('Обновить', 'Refresh'))), box));
  load();
};

PAGES.kernel = root => {
  const keep = h('input', { type: 'checkbox' });
  const cpu = h('div.stack', loading()), others = h('div.stack'), modules = h('div'), saved = h('div'), results = h('div');
  // reload whatever happened, so a refused value does not stay in its selector
  const set = (kind, target, value) => act('kernel_set', { kind, target, value, persist: keep.checked },
    keep.checked ? T('Применено и сохранено', 'Applied and saved') : T('Применено до перезагрузки', 'Applied until reboot')).then(load);
  const choose = (label, options, current, onpick, show = v => v) => h('div.row.spread', h('span', label),
    h('select', { 'aria-label': label, onchange: e => onpick(e.target.value) }, options.map(o => h('option', { value: o, selected: String(o) === String(current) }, show(o)))));
  let moduleRows = [];
  const moduleSearch = h('input', { type: 'search', placeholder: T('Найти модуль', 'Find a module'), oninput: () => drawModules() });
  const moduleName = h('input', { placeholder: T('Имя модуля', 'Module name') });
  const drawModules = () => {
    const q = moduleSearch.value.toLowerCase();
    fill(modules, h('div', { style: 'max-height:380px;overflow:auto' }, table([T('Модуль', 'Module'), { label: T('Размер', 'Size'), num: true }, T('Используется', 'Used by'), ''],
      moduleRows.filter(m => m.name.includes(q)).map(m => h('tr', h('td', m.name, ' ', m.protected && h('span.tag', T('важный', 'vital'))), h('td.num', bytes(m.size)),
        h('td.muted', m.by || (m.refs ? String(m.refs) : '')),
        h('td.actions', h('button.small', { disabled: m.refs > 0, onclick: () => set('module_unload', m.name, '') }, T('Выгрузить', 'Unload')),
          h('button.small.danger', { onclick: () => act('kernel_set', { kind: 'module_blacklist', target: m.name }, T('Не будет загружаться после перезагрузки', 'Will not load after reboot'), load) }, T('Запретить', 'Block')))))))) ;
  };
  const load = async () => {
    const k = await act('kernel', {});
    if (!k) return;
    fill(cpu, k.cpu.map((c, i) => h('div.stack',
      h('strong', i === 0 ? T('Энергоэффективные ядра', 'Efficiency cores') : T('Производительные ядра', 'Performance cores')),
      choose(T('Режим частоты', 'Governor'), c.governors, c.governor, v => set('governor', c.id, v)),
      choose(T('Минимум', 'Minimum'), c.frequencies, c.min, v => set('min_freq', c.id, v), ghz),
      choose(T('Максимум', 'Maximum'), c.frequencies, c.max, v => set('max_freq', c.id, v), ghz))));
    fill(others,
      k.devfreq.map(d => choose(d.id.includes('gpu') ? T('Графика, режим частоты', 'GPU governor') : T('Накопитель, режим частоты', 'Storage controller governor'), d.governors, d.governor, v => set('devfreq_governor', d.id, v))),
      k.disks.length && choose(T('Планировщик ввода-вывода (sda)', 'I/O scheduler (sda)'), k.disks[0].schedulers, k.disks[0].scheduler, v => set('scheduler', k.disks[0].id, v)),
      k.zram.map(z => facts([[T('Сжатая подкачка', 'Compressed swap'), `${bytes(z.size)}, ${z.algorithm}`]])));
    moduleRows = k.modules; drawModules();
    fill(saved, k.persisted.length ? table([T('Настройка', 'Setting'), T('Файл', 'File'), ''], k.persisted.map(p => h('tr', h('td.mono', p.line), h('td.muted.mono', p.file),
      h('td.actions', h('button.small.danger', { onclick: () => act('forget_persisted', { kind: p.kind, line: p.line }, T('Убрано, значение вернётся после перезагрузки', 'Removed; the default returns after reboot'), load) }, T('Убрать', 'Remove'))))))
      : h('p.muted', T('Панель ничего не сохраняла: после перезагрузки всё будет по умолчанию.', 'The panel has saved nothing: a reboot restores the defaults.')));
  };
  const sysctlQuery = h('input', { type: 'search', placeholder: T('Например, swappiness или net.ipv4', 'For example swappiness or net.ipv4') });
  const search = async () => {
    const rows = await act('sysctl', { query: sysctlQuery.value });
    if (!rows) return;
    fill(results, table([T('Параметр', 'Key'), T('Значение', 'Value'), ''], rows.map(r => {
      const input = h('input.mono', { value: r.value, disabled: !r.writable, 'aria-label': r.key });
      return h('tr', h('td.mono', r.key), h('td', input), h('td.actions', r.writable && h('button.small', { onclick: () => set('sysctl', r.key, input.value) }, T('Применить', 'Apply'))));
    })), rows.length === 150 && h('p.muted', T('Показаны первые 150, уточните запрос.', 'First 150 shown, narrow the search.')));
  };
  fill(root, head(T('Настройки ядра', 'Kernel settings'), T('Изменения действуют сразу. Чтобы они пережили перезагрузку, отметьте это перед изменением.', 'Changes apply at once. To keep them after a reboot, tick the box before changing.')),
    h('div.toolbar', h('label.check', keep, T('Сохранять после перезагрузки', 'Keep after reboot'))),
    h('div.stack',
      h('div.columns', panel(T('Частоты процессора', 'CPU frequency'), cpu), panel(T('Графика, диск, подкачка', 'GPU, disk, swap'), others)),
      panel(T('Параметры ядра (sysctl)', 'Kernel parameters (sysctl)'), h('form.toolbar', { onsubmit: e => { e.preventDefault(); search(); } }, sysctlQuery, h('button.primary', T('Найти', 'Search'))), results),
      panel(T('Модули ядра', 'Kernel modules'), h('form.toolbar', { onsubmit: e => { e.preventDefault(); if (moduleName.value) set('module_load', moduleName.value.trim(), ''); } }, moduleSearch, moduleName, h('button', T('Загрузить', 'Load'))), modules),
      panel(T('Что панель сохранила на телефоне', 'What the panel saved on the phone'), saved)));
  load();
};

function pinForm() {
  const field = (label, complete) => h('input', { type: 'password', maxlength: 8, autocomplete: complete, placeholder: label, 'aria-label': label });
  const old = field(T('Нынешний PIN', 'Current PIN'), 'current-password');
  const next = field(T('Новый PIN', 'New PIN'), 'new-password');
  const again = field(T('Новый ещё раз', 'New PIN again'), 'new-password');
  return h('form.stack', { onsubmit: async e => {
    e.preventDefault();
    if (next.value.length !== 8) return toast(T('PIN состоит из 8 символов', 'The PIN is 8 characters'), true);
    if (next.value !== again.value) return toast(T('Новые PIN не совпадают', 'The new PINs differ'), true);
    const { status, data } = await post('/api/pin', { pin: old.value, new_pin: next.value });
    if (status === 200) { old.value = next.value = again.value = ''; toast(T('PIN изменён', 'PIN changed')); }
    else if (data.locked) signin();
    else toast(status === 403 ? T(`Нынешний PIN неверен. Осталось попыток: ${data.left}`, `Wrong current PIN. Tries left: ${data.left}`) : data.error, true);
  } }, h('p.muted', T('8 любых символов. Три неверных ввода блокируют панель.', '8 characters of any kind. Three wrong entries lock the panel.')), old, next, again, h('div.row', h('button', T('Сменить PIN', 'Change PIN'))));
}

PAGES.system = root => {
  const general = h('div.stack', loading()), list = h('div'), output = h('div'), about = h('div'), mirrorBox = h('div', loading()), soundBox = h('div', loading()), modeBox = h('div', loading());
  const load = async () => {
    const s = await act('system', {});
    if (!s) return;
    const name = h('input', { value: s.hostname, 'aria-label': T('Имя телефона', 'Host name') });
    const zones = h('select', { 'aria-label': T('Часовой пояс', 'Time zone'), onchange: e => act('set_timezone', { zone: e.target.value }, T('Пояс изменён', 'Time zone changed')).then(load) },
      s.timezones.map(z => h('option', { value: z, selected: z === s.timezone }, z)));
    const toggle = (label, note, on, onchange) => h('div', h('label.check', h('input', { type: 'checkbox', checked: on, onchange: e => onchange(e.target.checked) }), label), h('div.muted', note));
    fill(general,
      h('form.row.spread', { onsubmit: e => { e.preventDefault(); act('set_hostname', { name: name.value }, T('Имя изменено', 'Renamed'), load); } }, h('span', T('Имя телефона', 'Host name')), h('span.row', name, h('button', T('Сменить', 'Rename')))),
      h('div.row.spread', h('span', T('Часовой пояс', 'Time zone')), zones),
      h('div.row.spread', h('span', T('Часы', 'Clock')), h('span.state', h('span.dot.' + (s.synced ? 'good' : 'warn')), s.synced ? T('синхронизированы', 'synchronised') : T('не синхронизированы', 'not synchronised'))),
      toggle(T('Не засыпать', 'Never suspend'), T('Без этого телефон уснёт через пару минут без связи.', 'Without this the phone sleeps after a couple of idle minutes.'), s.nosuspend, v => act('set_autosuspend', { off: v }, T('Готово', 'Done')).then(load)),
      toggle(T('Графическая оболочка', 'Graphical shell'), T('Вместе с ней уходят её службы. Что телефон без неё не уснёт и сеть останется, не проверено.', 'Its services go with it. That the phone stays awake and on the network without it has not been tested.'), s.graphics, v => act('set_graphics', { on: v }, T('Готово', 'Done')).then(load)));
  };
  const query = h('input', { type: 'search', placeholder: T('Название пакета', 'Package name') });
  const available = h('input', { type: 'checkbox' });
  const pkg = async (action, name) => {
    const params = { action, name };
    if (action === 'del') {
      params.with = await act('package_action', { action: 'plan', name });
      if (!params.with) return;
    }
    act('package_action', params, T('Готово', 'Done'), r => { fill(output, h('pre.mono', r.output)); search(); });
  };
  const search = async () => {
    fill(list, loading());
    const rows = await act('packages', { query: query.value, available: available.checked });
    fill(list, rows && h('div', { style: 'max-height:380px;overflow:auto' }, table([T('Пакет', 'Package'), T('Версия', 'Version'), ''], rows.map(r => h('tr',
      h('td', h('div', r.name), r.description && h('div.muted', { style: 'font-size:12px' }, r.description)), h('td.muted.mono', r.version),
      h('td.actions', available.checked ? h('button.small', { onclick: () => pkg('add', r.name) }, T('Установить', 'Install')) : h('button.small.danger', { onclick: () => pkg('del', r.name) }, T('Удалить', 'Remove'))))))));
  };
  const long = async (action, note) => {
    fill(output, h('p.muted', note));
    const r = await act('package_action', { action });
    fill(output, r && h('pre.mono', r.output || T('Всё актуально', 'Everything is up to date')));
  };
  const power = action => act('power_action', { action }, action === 'reboot' ? T('Перезагружается, связь вернётся через минуту', 'Rebooting; the link returns in a minute') : T('Выключается', 'Shutting down'));
  fill(root, head(T('Система', 'System')),
    h('div.columns',
      h('div.stack',
        panel(T('Основное', 'General'), general),
        panel(T('Режим работы', 'Power mode'), modeBox),
        panel(T('Кнопки телефона', 'Phone keys'), soundBox),
        panel(T('Питание', 'Power'), h('div.row', h('button', { onclick: () => power('reboot') }, T('Перезагрузить', 'Reboot')), h('button.danger', { onclick: () => power('poweroff') }, T('Выключить', 'Power off')))),
        panel(T('Зеркало пакетов', 'Package mirror'), mirrorBox),
        panel(T('О телефоне', 'About'), about),
        live.state && live.state.auth && panel(T('PIN панели', 'Panel PIN'), pinForm())),
      panel(T('Пакеты', 'Packages'),
        h('form.toolbar', { onsubmit: e => { e.preventDefault(); search(); } }, query, h('label.check', available, T('в скачанном списке репозитория', 'in the downloaded repository index')), h('button.primary', T('Найти', 'Search'))),
        h('div.toolbar', h('button.small', { onclick: () => long('update', T('Обновляю список пакетов…', 'Updating the package index…')) }, T('Обновить список', 'Update index')),
          h('button.small', { onclick: () => long('upgradable', T('Проверяю, это может занять пару минут…', 'Checking, this can take a couple of minutes…')) }, T('Что можно обновить', 'What can be upgraded'))),
        output, list)));
  const loadMirrors = async () => {
    const m = await act('mirrors', {});
    if (!m) return;
    const own = h('input', { type: 'text', class: 'grow', placeholder: 'https://…/postmarketos', 'aria-label': T('Свой адрес зеркала', 'Another mirror address') });
    const tries = [];
    const row = (name, base) => {
      const result = h('span.muted', '');
      const test = async () => {
        result.textContent = T('качаю…', 'downloading…');
        const r = await act('mirror_test', { base: base() });
        result.textContent = !r ? '' : r.ok ? T(`отвечает: ${bytes(r.bytes)} за ${r.seconds} с`, `works: ${bytes(r.bytes)} in ${r.seconds} s`) : T('не отдаёт список пакетов', 'does not deliver the package list');
        result.className = r && !r.ok ? 'bad-text' : 'muted';
      };
      tries.push(test);
      return h('tr', h('td', name, ' ', base() === m.current && h('span.tag', T('сейчас', 'current'))), h('td', result),
        h('td.actions', h('button.small', { onclick: test }, T('Проверить', 'Test')),
          h('button.small', { onclick: () => act('mirror_set', { base: base() }, T('Зеркало переключено, список пакетов обновлён', 'Mirror switched, package index updated'), loadMirrors) }, T('Выбрать', 'Use'))));
    };
    const rows = m.known.map(k => row(k.official ? k.name + T(' (официальное)', ' (official)') : k.name, () => k.base));
    const custom = h('tr', h('td', { colspan: 3 }, h('div.row', own, h('button.small', { onclick: () => act('mirror_set', { base: own.value.trim() }, T('Зеркало переключено', 'Mirror switched'), loadMirrors) }, T('Выбрать этот', 'Use this one')))));
    fill(mirrorBox,
      h('p.muted', T('Откуда телефон берёт пакеты postmarketOS. Подписи пакетов проверяются, откуда бы они ни пришли. Если список не обновится, вернётся прежнее зеркало.', 'Where the phone takes postmarketOS packages from. Signatures are checked wherever they come from. If the index does not update, the previous mirror comes back.')),
      table([T('Зеркало', 'Mirror'), T('Проверка с телефона', 'Test from the phone'), ''], [...rows, custom]),
      h('div.row', { style: 'margin-top:12px' },
        h('button.small', { onclick: () => tries.forEach(t => t()) }, T('Проверить все', 'Test all')),
        m.original && h('button.small', { onclick: () => act('mirror_restore', {}, T('Вернули исходный список', 'Original list restored'), loadMirrors) }, T('Вернуть исходное', 'Restore the original'))));
  };
  loadMirrors();
  const modes = [
    ['economical', modeName('economical'), T('Частоты процессора и графики ограничены: под нагрузкой медленнее, зато ток меньше.', 'Processor and graphics clocks are capped: slower under load, but drawing less.')],
    ['balanced', modeName('balanced'), T('Обычная работа телефона, ничего не изменено.', 'The phone as usual, nothing is changed.')],
    ['performance', modeName('performance'), T('Процессор не сбавляет частоту, Wi-Fi не дремлет. Без зарядного телефон работает как в сбалансированном, если не включить режим и для батареи.', 'The processor keeps its top clock and Wi-Fi never dozes. Without a charger the phone works as balanced, unless the mode is turned on for the battery too.')],
  ];
  // comes with every live reading, so the slider is seen here at once; drawn anew only when it changed
  let modeNow = '';
  const showModes = m => {
    const key = JSON.stringify(m || null);
    if (key === modeNow) return;
    modeNow = key;
    if (!m) return fill(modeBox, h('p.muted', T('Не удалось узнать режим', 'Could not get the mode')));
    if (!m.installed) return fill(modeBox, h('p.muted', T('На телефоне нет программы для режимов', 'The phone has no program for the modes')));
    fill(modeBox,
      m.chosen !== m.applied && h('p', h('span.dot.warn'), ' ', T('Зарядного нет или оно слабое: пока телефон работает как в сбалансированном.', 'No charger, or a weak one: for now the phone works as balanced.')),
      table([T('Режим', 'Mode'), ''], modes.map(([id, name, note]) => h('tr', h('td', name, ' ', m.chosen === id && h('span.tag', id === 'performance' && m.anyway ? T('сейчас, и от батареи', 'current, on battery too') : T('сейчас', 'current')), h('div.muted', { style: 'font-size:12px' }, note)),
        h('td.actions',
          h('button.small', { disabled: m.chosen === id && !m.anyway, onclick: () => act('mode_set', { id }, T('Режим: ', 'Mode: ') + name, loadModes) }, id === 'performance' ? T('С зарядным', 'On a charger') : T('Выбрать', 'Use')),
          id === 'performance' && h('button.small', { disabled: m.chosen === id && m.anyway, onclick: () => act('mode_set', { id, anyway: true }, T('Режим: ', 'Mode: ') + name, loadModes) }, T('И от батареи', 'On battery too')))))),
      h('p.muted', { style: 'margin-top:12px' }, T('То же делает переключатель сбоку телефона: вверх экономичный, посередине сбалансированный, вниз производительный (от батареи он включается только здесь). Действует то, что тронуто последним.', 'The slider on the side of the phone does the same: top economical, middle balanced, bottom performance (on battery only from here). Whatever was touched last wins.')));
  };
  const loadModes = async () => showModes(await act('modes', {}));
  loadModes();
  const themeWords = {
    flute: [T('Флейта', 'Flute'), T('чистая нота с лёгким дыханием', 'a clear note with a little breath')],
    breath: [T('Выдох', 'Breath'), T('почти один воздух', 'almost only air')],
    drop: [T('Капля', 'Drop'), T('округлый звук, быстро скользит вверх', 'a round sound that slides up quickly')],
  };
  const soundErrors = {
    'the volume is zero': T('Громкость телефона на нуле, прибавьте её кнопкой на телефоне', 'The phone’s volume is zero, turn it up with its key'),
    'the sound server does not answer': T('Звук на телефоне сейчас не работает', 'Sound does not work on the phone at the moment'),
    'the camera is at work': T('Камера открыта или снимает: проверка возможна после снимка или закрытия камеры', 'The camera is open or shooting: try after the picture or once the camera is closed'),
    'this event is silent': T('Для этого события всё выключено', 'Nothing is set for this event'),
  };
  const eventNames = {
    open: T('Камера открылась', 'The camera opens'), pressed: T('Нажатие на съёмку принято', 'A press for a picture is taken'),
    shutter: T('Началась съёмка кадров', 'The frames begin'), taken: T('Кадры сняты, идёт обработка', 'Frames are in, processing'),
    ready: T('Снимок готов', 'The picture is ready'), failed: T('Снимок не получился', 'The picture failed'),
    busy: T('Нажатие не принято, камера занята', 'A press is refused, the camera is busy'), close: T('Камера закрылась', 'The camera closes'),
    volume: T('Изменилась громкость', 'The volume changes'), charge: T('Заряд по нажатию питания', 'The charge, on a press of power'),
    mode: T('Переключили ползунок режимов', 'The mode slider is moved'), plugged: T('Подключили зарядку', 'A charger is connected'),
    unplugged: T('Отключили зарядку', 'The charger is disconnected'), sleep: T('Телефон засыпает', 'The phone falls asleep'),
    wake: T('Телефон проснулся', 'The phone wakes'), awake: T('Телефон не может уснуть', 'The phone cannot fall asleep'),
  };
  const eventGroups = [
    [T('Съёмка и обработка', 'Taking and processing'), ['open', 'pressed', 'shutter', 'taken', 'ready', 'failed', 'busy', 'close']],
    [T('Кнопки', 'Keys'), ['volume', 'charge', 'mode']],
    [T('Зарядка и сон', 'Charger and sleep'), ['plugged', 'unplugged', 'sleep', 'wake', 'awake']],
  ];
  const signalWords = {
    sound: { '-': T('без звука', 'no sound'), open: T('открытие', 'opening'), close: T('закрытие', 'closing'), shutter: T('щелчок', 'click'), ready: T('две ноты', 'two notes'),
      sleep: T('засыпание', 'falling asleep'), wake: T('пробуждение', 'waking'), refuse: T('отказ', 'refusal'), level03: T('низкая нота', 'low note'), level07: T('средняя нота', 'middle note'), level11: T('высокая нота', 'high note') },
    buzz: { '-': T('без вибрации', 'no buzz'), tick: T('тик', 'tick'), short: T('короткая', 'short'), two: T('две коротких', 'two short'), three: T('три коротких', 'three short'),
      long: T('длинная', 'long'), longs: T('две длинных', 'two long'), fall: T('длинная и короткая', 'long and short'), rise: T('две коротких и длинная', 'two short and a long') },
  };
  const loadSounds = async () => {
    const c = await act('sounds', {});
    if (!c) return fill(soundBox, h('p.muted', T('Не удалось получить список', 'Could not get the list')));
    if (!c.installed) return fill(soundBox, h('p.muted', T('На телефоне нет программы для кнопок', 'The phone has no program for its keys')));
    const plays = [];
    const listen = async (button, theme) => {
      const label = button.textContent;
      for (const b of plays) b.disabled = true;
      button.textContent = T('Играет…', 'Playing…');
      try { await call('sounds_play', { theme }); } catch (e) { if (e.message !== 'cancelled') toast(soundErrors[e.message] || e.message, true); }
      button.textContent = label;
      for (const b of plays) b.disabled = false;
    };
    fill(soundBox,
      h('div', { style: 'margin-bottom:18px' },
        h('label.check', h('input', { type: 'checkbox', checked: c.prepare, onchange: e => act('keys_prepare', { on: e.target.checked }, T('Подействует при следующем открытии камеры', 'Takes effect when the camera is opened next')).then(loadSounds) }), T('Подготовка перед снимком', 'Get ready before the picture')),
        h('div.muted', T('Включена: после нажатия камера ещё настраивается, около секунды с рук и до семи в темноте. Выключена: всё готово заранее, и съёмка начинается сразу.', 'On: the camera still sets itself up after the press, about a second in the hand and up to seven in the dark. Off: all is ready beforehand and the picture begins at once.'))),
      h('p.muted', T('Звуки: камера, снимок и громкость на самом телефоне. «Послушать» проигрывает звуки через его динамик.', 'Sounds: camera, shutter and volume on the phone itself. “Listen” plays them through its speaker.')),
      table([T('Тема', 'Theme'), ''], c.themes.map(t => {
        const [name, note] = themeWords[t.id] || [t.label, ''];
        const play = h('button.small', { onclick: () => listen(play, t.id) }, T('Послушать', 'Listen'));
        plays.push(play);
        return h('tr', h('td', name, ' ', t.chosen && h('span.tag', T('сейчас', 'current')), note && h('div.muted', { style: 'font-size:12px' }, note)),
          h('td.actions', play, h('button.small', { disabled: t.chosen, onclick: () => act('sounds_set', { theme: t.id }, T('Тема звуков: ', 'Key sounds: ') + name, loadSounds) }, T('Выбрать', 'Use'))));
      })), signalTable(c.signals, plays));
  };
  const signalTable = (signals, plays) => {
    if (!signals || !signals.events.length) return null;
    const choice = (event, kind) => {
      const part = event[kind];
      if (part.kind === 'none') return h('span.muted', '—');
      const counted = part.kind === 'count';
      const values = counted ? ['on', '-'] : signals[kind === 'sound' ? 'sounds' : 'buzzes'];
      const word = v => counted && v === 'on' ? T('включено', 'on') : counted ? T('выключено', 'off') : signalWords[kind][v] || v;
      const box = h('select', { 'aria-label': (eventNames[event.id] || event.id) + ', ' + (kind === 'sound' ? T('звук', 'sound') : T('вибрация', 'buzz')),
        onchange: () => act('signal_set', { id: event.id, kind, value: box.value }, T('Сохранено', 'Saved')).then(loadSounds) },
        values.map(v => h('option', { value: v, selected: v === part.value }, word(v))));
      return box;
    };
    const row = event => {
      const play = h('button.small', { onclick: async () => {
        for (const b of plays) b.disabled = true;
        try { await call('signal_try', { id: event.id }); } catch (e) { if (e.message !== 'cancelled') toast(soundErrors[e.message] || e.message, true); }
        for (const b of plays) b.disabled = false;
      } }, T('Проверить', 'Try'));
      plays.push(play);
      return h('tr', h('td', eventNames[event.id] || event.id), h('td', choice(event, 'sound')), h('td', choice(event, 'buzz')), h('td.actions', play));
    };
    const known = new Map(signals.events.map(e => [e.id, e]));
    const rows = eventGroups.flatMap(([title, ids]) => [h('tr', h('th', { colspan: 4 }, title)), ...ids.filter(id => known.has(id)).map(id => row(known.get(id)))]);
    return h('div.signals', { style: 'margin-top:22px' },
      h('p.muted', T('Что телефон проигрывает и как вибрирует на каждое событие. Меняется сразу, перезапуск не нужен.', 'What the phone plays and how it buzzes on each event. Takes effect at once.')),
      table([T('Событие', 'Event'), T('Звук', 'Sound'), T('Вибрация', 'Buzz'), ''], rows),
      h('p.muted', { style: 'font-size:12px' }, T('У начала кадров и у нажатия нет вибрации: в первом случае она смажет кадры, во втором камера примет её за дрожание рук. «Снимок не получился» остаётся единственным знаком о потерянном снимке. Съёмка и обработка озвучиваются только при съёмке кнопками телефона. Сигналы долгого удержания питания для сна не отключаются.',
        'No buzz when the frames begin or at the press: the first would blur the frames, the second would look like a shaking hand to the camera. “The picture failed” is the only sign of a lost picture. Taking and processing are signalled for pictures taken with the phone’s keys only. The buzzes of holding power for sleep cannot be turned off.')));
  };
  loadSounds();
  const i = live.state && live.state.info;
  if (i) fill(about, facts([[T('Модель', 'Model'), i.model], [T('Система', 'System'), i.os], [T('Ядро', 'Kernel'), i.kernel], [T('Архитектура', 'Architecture'), i.arch]]),
    h('p.muted', { style: 'margin-top:14px' }, T('Параметры загрузки (только чтение, меняются перепрошивкой)', 'Boot command line (read only, changes need a reflash)')),
    h('div.mono', { style: 'max-height:120px;overflow:auto;overflow-wrap:anywhere' }, i.cmdline));
  load(); search();
  return { update: m => { if (m.mode) showModes(m.mode); } };
};

// -- battery ------------------------------------------------------------------

// Values over real time. A long silence (the phone was off) stays a gap.
function timeline(rows, { from, to, max, gap, format, color, name }) {
  const node = svg('svg', { class: 'timeline', viewBox: '0 0 600 120', preserveAspectRatio: 'none', role: 'img', 'aria-label': name });
  const x = t => (t - from) / (to - from) * 600;
  const y = v => 116 - Math.min(v, max) / (max || 1) * 112;
  [0, .5, 1].forEach(k => node.append(svg('line', { class: 'grid', x1: 0, x2: 600, y1: 116 - 112 * k, y2: 116 - 112 * k })));
  let run = [];
  const draw = () => {
    if (run.length === 1) run.push([run[0][0] + 2, run[0][1]]);
    if (run.length) node.append(svg('path', { d: 'M' + run.map(p => p[0].toFixed(1) + ',' + p[1].toFixed(1)).join('L'), style: `stroke:var(${color})` }));
    run = [];
  };
  rows.forEach((r, i) => { if (i && gap && r[0] - rows[i - 1][0] > gap) draw(); run.push([x(r[0]), y(r[1])]); });
  draw();
  node.addEventListener('pointermove', e => {
    const box = node.getBoundingClientRect(), t = from + (e.clientX - box.left) / box.width * (to - from);
    const row = rows.reduce((a, r) => (!a || Math.abs(r[0] - t) < Math.abs(a[0] - t) ? r : a), null);
    if (row) tip.show(`${when(row[0])}\n${name}: ${format(row[1])}`, e.clientX, e.clientY);
  });
  node.addEventListener('pointerleave', tip.hide);
  return h('div.chart', h('div.axis-y', h('span', format(max)), h('span', format(max / 2)), h('span', format(0))),
    h('div', node, h('div.axis-x', h('span', when(from)), h('span', when((from + to) / 2)), h('span', T('сейчас', 'now')))));
}

// who is who among the names the recorder (phone-power) gives
const PROGRAMS = {
  'phone-buttons': ['Кнопки и камера', 'Keys and camera'], 'phone-panel-photo': ['Снимок из панели', 'Photo from the panel'],
  panel: ['Панель (этот сайт)', 'This panel'], 'phone-power': ['Этот учёт', 'This record'], 'phone-guard': ['Сторож', 'Guard'],
  NetworkManager: ['Сеть', 'Network'], wpa_supplicant: ['Связь Wi-Fi', 'Wi-Fi link'], ModemManager: ['Модем', 'Modem'],
  'systemd-journald': ['Журнал системы', 'System journal'], upower: ['Учёт батареи', 'Battery service'], systemd: ['Система', 'System'],
  shell: ['Оболочка телефона', 'Phone shell'], ssh: ['Вход по SSH', 'SSH session'], 'sleep-inhibitor': ['Запрет засыпания', 'Sleep blocker'],
  'systemd-oomd': ['Защита памяти', 'Memory guard'], 'systemd-udevd': ['Учёт устройств', 'Device manager'], sshd: ['Служба SSH', 'SSH service'], pipewire: ['Звук', 'Sound'], pulseaudio: ['Звук', 'Sound'],
};
const program = name => { const p = PROGRAMS[name.replace(/^phone-panel-photo-.*/, 'phone-panel-photo')]; return p ? T(...p) : name; };
const cpuTime = s => (s < 120 ? Math.round(s) + T(' с', 's') : duration(s));

// The draw over time and, under it on the same time axis, what was going on. Only the line has a scale: a row says when
function lanes(power, to) {
  const { from, width, buckets, top } = power;
  const x = t => Math.max(0, Math.min(1000, (t - from) / (to - from) * 1000));
  const draws = buckets.filter(b => b.ma !== null);
  const max = Math.max(50, ...draws.map(b => b.ma)) * 1.1;
  const line = svg('svg', { class: 'timeline draw', viewBox: '0 0 1000 120', preserveAspectRatio: 'none', role: 'img', 'aria-label': T('Расход из батареи, мА', 'Draw from the battery, mA') });
  [0, .5, 1].forEach(k => line.append(svg('line', { class: 'grid', x1: 0, x2: 1000, y1: 116 - 112 * k, y2: 116 - 112 * k })));
  // a flat step for each bucket, joined only with the neighbour
  let d = '', last = null;
  draws.forEach(b => {
    const y = (116 - b.ma / max * 112).toFixed(1);
    d += (last !== null && b.t - last <= width * 1.5 ? 'L' : 'M') + x(b.t).toFixed(1) + ',' + y + 'L' + x(b.t + width).toFixed(1) + ',' + y;
    last = b.t;
  });
  if (d) line.append(svg('path', { d, style: 'stroke:var(--s2)' }));
  const strip = (value, color) => {
    const node = svg('svg', { class: 'strip', viewBox: '0 0 1000 10', preserveAspectRatio: 'none', 'aria-hidden': 'true' });
    buckets.forEach(b => {
      const v = Math.min(1, value(b));
      if (v > 0.005) node.append(svg('rect', { x: x(b.t), width: x(b.t + width) - x(b.t), y: 0, height: 10, style: `fill:var(${color});opacity:${(.25 + .75 * v).toFixed(2)}` }));
    });
    return node;
  };
  const most = f => Math.max(1e-9, ...buckets.map(f));
  const maxKb = most(b => b.kb), maxCpu = most(b => Math.max(0, ...top.map(n => b.u[n] || 0)));
  const hardware = [
    [T('Сон', 'Asleep'), b => b.z / b.s],
    [T('Зарядка', 'Charger'), b => 1 - b.battery / b.s],
    [T('Камера', 'Camera'), b => (b.cam >= 1 ? Math.max(.3, b.cam / b.s * 3) : 0)],
    [T('Фонарь', 'Lamp'), b => (b.lamp ? 1 : 0)],
    [T('Передача по Wi-Fi', 'Wi-Fi traffic'), b => b.kb / maxKb],
    [T('USB включён', 'USB on'), b => (b.usb ? .5 : 0)],
    [T('Производительный режим', 'Performance mode'), b => b.perf / b.s],
  ].filter(([, f]) => buckets.some(b => f(b) > 0.005));
  const rows = [
    ...hardware.map(([name, f]) => [name, strip(f, '--s1')]),
    // any activity leaves a mark, however small beside the busiest one
    ...top.map(n => [program(n), strip(b => (b.u[n] ? Math.max(.01, b.u[n] / maxCpu) : 0), '--s3')]),
  ];
  const cross = h('div.crosshair');
  cross.hidden = true;
  const node = h('div.lanes',
    h('div.axis-y', h('span', Math.round(max) + T(' мА', ' mA')), h('span', Math.round(max / 2)), h('span', '0')), line,
    rows.map(([name, s]) => [h('span.lane-name', name), s]),
    h('span'), h('div.axis-x', h('span', when(from)), h('span', when((from + to) / 2)), h('span', T('сейчас', 'now'))),
    cross);
  node.addEventListener('pointermove', e => {
    const plot = line.getBoundingClientRect(), box = node.getBoundingClientRect();
    const t = from + (e.clientX - plot.left) / plot.width * (to - from);
    const b = e.clientX >= plot.left && buckets.find(b => t >= b.t && t < b.t + width);
    cross.hidden = !b;
    if (!b) return tip.hide();
    cross.style.left = (e.clientX - box.left) + 'px';
    tip.show([
      `${when(b.t)} – ${when(b.t + width)}`,
      b.ma !== null ? `${T('Расход', 'Draw')}: ${b.ma} ${T('мА', 'mA')}` : b.battery < b.s / 2 ? T('На зарядке', 'On the charger') : T('Расход не измерен', 'Draw not measured'),
      b.z >= 1 && `${T('Спал', 'Asleep')}: ${cpuTime(b.z)}`,
      b.cam >= 1 && `${T('Камера', 'Camera')}: ${cpuTime(b.cam)}`,
      b.lamp && T('Горел фонарь', 'The lamp was on'),
      b.kb >= 1 && `Wi-Fi: ${bytes(b.kb * 1024)}`,
      ...Object.entries(b.u).sort((a, c) => c[1] - a[1]).map(([n, s]) => `${program(n)}: ${cpuTime(s)} ${T('процессора', 'of processor')}`),
    ].filter(Boolean).join('\n'), e.clientX, e.clientY);
  });
  node.addEventListener('pointerleave', () => { cross.hidden = true; tip.hide(); });
  return node;
}

PAGES.battery = root => {
  const now = h('div', loading()), charts = h('div', loading()), policy = h('div');
  const since = h('div', loading()), used = h('div', loading()), where = h('div'), who = h('div');
  let hours = 24, latest = null, history = null, alive = true, asked = 0;
  const range = h('div.row');
  const watts = b => Math.abs(b.current * b.voltage);
  const draw = () => {
    fill(range, [[6, T('6 часов', '6 hours')], [24, T('Сутки', 'A day')], [72, T('3 дня', '3 days')], [168, T('Неделя', 'A week')]]
      .map(([n, label]) => h('button.small' + (hours === n ? '.primary' : ''), { onclick: () => { hours = n; load(); } }, label)));
    if (!history) return;
    const to = history.now, from = to - history.hours * 3600;
    const charge = history.charge.slice();
    if (latest && latest.battery) charge.push([to, latest.battery.capacity, '']);
    const rate = history.rate;
    const top = Math.max(1, ...rate.map(r => r[1])) * 1.1;
    fill(charts,
      h('h2', T('Заряд', 'Charge')),
      charge.length > 1 ? timeline(charge, { from, to, max: 100, format: v => Math.round(v) + ' %', color: '--s1', name: T('Заряд', 'Charge') }) : h('p.muted', T('Пока мало записей', 'Too few records yet')),
      h('h2', { style: 'margin-top:20px' }, T('Расход и зарядка, Вт', 'Power in and out, W')),
      rate.length > 1 ? timeline(rate, { from, to, max: top, gap: Math.max(900, history.hours * 3600 / 240 * 3), format: v => v.toFixed(2) + T(' Вт', ' W'), color: '--s2', name: T('Мощность', 'Power') }) : h('p.muted', T('Пока мало записей', 'Too few records yet')),
      h('p.muted', { style: 'margin-top:10px' }, T('Записи ведёт сам телефон (служба upower), панель их только читает.', 'The phone keeps these records itself (upower); the panel only reads them.')));
    drawPower();
    drawStretch();
    const p = history.policy;
    fill(policy, facts([
      p.PercentageLow && [T('«Мало заряда»', '“Low”'), parseFloat(p.PercentageLow) + ' %'],
      p.PercentageCritical && [T('«Критически мало»', '“Critical”'), parseFloat(p.PercentageCritical) + ' %'],
      p.PercentageAction && [T('Телефон выключится сам', 'The phone powers off'), parseFloat(p.PercentageAction) + ' %' + (p.CriticalPowerAction ? ` (${p.CriticalPowerAction})` : '')],
    ]),
      h('p.muted', { style: 'margin-top:10px' }, T('Включить выключенный телефон можно только кнопкой на нём. Это настройка службы; на практике выключение не проверялось.', 'A phone that is off can only be started with its button. This is the service’s setting; the shutdown itself has not been tried.')),
      h('p.muted', T('Предела заряда, например 80 %, здесь нет: драйвер зарядки на этом телефоне такой настройки не отдаёт.', 'There is no charge limit, at 80 % for example: the charger driver on this phone offers no such setting.')));
  };
  const drawPower = () => {
    const power = history.power;
    if (!power) {
      fill(used, h('p.muted', T('Подробного учёта на телефоне нет: его ведёт программа phone-power из этого репозитория.', 'The phone keeps no detailed record: the program phone-power of this repository does that.')));
      fill(where); fill(who);
      return;
    }
    if (!power.buckets.length) {
      fill(used, h('p.muted', T('Записи только начались: первая появится через пару минут.', 'The record has only just begun: the first line comes in a couple of minutes.')));
      fill(where); fill(who);
      return;
    }
    fill(used, lanes(power, history.now),
      h('p.muted', { style: 'margin-top:10px' }, T(`Измеряется только батарея целиком. Дорожки показывают, что было в то же время, а не сколько каждая потратила. Подробности записываются с ${when(power.first)}.`,
        `Only the battery as a whole is measured. The rows show what went on at the same time, not what each of them took. The detailed record begins ${when(power.first)}.`)));
    const KINDS = { asleep: T('Во сне', 'Asleep'), camera: T('С камерой', 'With the camera'), performance: T('В производительном режиме', 'In performance mode'), busy: T('Был занят', 'Busy'), quiet: T('Без дела', 'Idle') };
    const split = power.split.filter(r => r[1] >= 30);
    fill(where, panel(T('Куда ушёл заряд', 'Where the charge went'),
      split.length ? table([T('Что делал телефон', 'What the phone did'), T('Сколько', 'For'), T('мА·ч', 'mAh'), T('В среднем, мА', 'Average, mA')],
        split.map(([k, s, mah]) => h('tr', h('td', KINDS[k]), h('td', duration(s)), h('td', mah.toFixed(0)), h('td', s >= 300 ? Math.round(mah * 3600 / s) : '–'))))
        : h('p.muted', T('За это время на батарее записей нет', 'No record on the battery in this time')),
      h('p.muted', { style: 'margin-top:10px' }, T('Только время без зарядного. Счётчик заряда считает целыми мА·ч, поэтому короткие отрезки грубы.', 'Time off the charger only. The gauge counts whole mAh, so short stretches are rough.'))));
    const total = power.programs.reduce((a, r) => a + r[1], 0) + power.rest_cpu;
    const share = s => (total ? Math.round(s / total * 100) + ' %' : '–');
    fill(who, panel(T('Программы по времени процессора', 'Programs by processor time'),
      table([T('Программа', 'Program'), T('Время процессора', 'Processor time'), T('Доля', 'Share')],
        [...power.programs.map(([n, s]) => [program(n), s]), [T('Ядро, короткие запуски и остальное', 'Kernel, short runs and the rest'), power.rest_cpu]].filter(r => r[1] >= 1)
          .map(([n, s]) => h('tr', h('td', n), h('td', cpuTime(s)), h('td', share(s))))),
      h('p.muted', { style: 'margin-top:10px' }, T('Это не миллиамперы: процессор лишь часть расхода.', 'These are not milliamps: the processor is only a part of the draw.'))));
  };
  // how long the phone has been without the charger, from upower's whole record
  const drawStretch = () => {
    const st = history.stretch, b = latest && latest.battery, power = history.power;
    if (!st) return fill(since, h('p.muted', T('Отрезков без зарядного в записях нет', 'The records hold no time off the charger')));
    const end = st.end || history.now, to = st.end ? st.to : b ? b.capacity : null, long = end - st.start;
    const s = power && power.session;
    fill(since, facts([
      [st.end ? T('Последний раз без зарядного', 'Last time off the charger') : T('Без зарядного уже', 'Off the charger for'), (st.whole ? '' : T('не меньше ', 'at least ')) + duration(long)],
      [T('Когда', 'When'), when(st.start) + ' – ' + (st.end ? when(st.end) : T('сейчас', 'now'))],
      to !== null && [T('Заряд', 'Charge'), `${Math.round(st.from)} % → ${Math.round(to)} %`],
      to !== null && long >= 1800 && st.from - to >= 2 && [T('В среднем за час', 'Per hour'), ((st.from - to) / long * 3600).toFixed(1) + ' %'],
      s && s.recorded >= 60 && [T('Из этого спал', 'Of that, asleep'), duration(s.asleep) + (s.recorded < long * .9 ? T(` (подробности есть за ${duration(s.recorded)})`, ` (details cover ${duration(s.recorded)})`) : '')],
    ]));
  };
  // how long it lasts, judged by the charge lost since the cable was pulled
  const estimate = b => {
    const st = history && history.stretch;
    if (!st || st.end) return null;
    const spent = st.from - b.capacity, seconds = history.now - st.start;
    if (spent < 2 || seconds < 1800) return T('посчитаю, когда уйдёт хотя бы 2 % и пройдёт полчаса', 'known after 2 % and half an hour');
    const hours_ = Math.round(Math.max(0, b.capacity - (parseFloat(history.policy.PercentageAction) || 3)) / spent * seconds / 3600);
    const span = hours_ >= 24 ? T(`${Math.floor(hours_ / 24)} д ${hours_ % 24} ч`, `${Math.floor(hours_ / 24)}d ${hours_ % 24}h`) : T(`${hours_} ч`, `${hours_}h`);
    return T('примерно ', 'about ') + span + (spent < 10 ? T(', оценка грубая', ', a rough guess') : '');
  };
  const show = () => {
    const m = latest, b = m && m.battery;
    if (!b) return;
    fill(now, facts([
      [T('Заряд', 'Charge'), b.capacity + ' %'],
      [T('Питание', 'Power source'), cabled(m) ? T('кабель', 'cable') : T('батарея', 'battery')],
      [cabled(m) ? T('Мощность в батарею или из неё', 'Power into or out of the battery') : T('Расход сейчас', 'Draw now'), watts(b).toFixed(2) + T(' Вт', ' W')],
      !cabled(m) && [T('Хватит ещё', 'Time left'), estimate(b) || T('пока не посчитать', 'not known yet')],
      [T('Температура', 'Temperature'), deg(b.temp)],
      [T('Состояние по драйверу', 'Driver state'), b.status],
    ]));
  };
  const load = async () => {
    asked = Date.now();
    const r = await act('battery_history', { hours });
    if (!alive || !r) return;
    history = r;
    draw(); show();
  };
  fill(root, head(T('Батарея', 'Battery'), T('Сколько заряда, как быстро он уходит и что будет, когда кончится.', 'How much charge there is, how fast it goes and what happens when it runs out.')),
    h('div.stack',
      h('div.columns', panel(T('Сейчас', 'Now'), now), panel(T('Когда заряд кончается', 'When it runs low'), policy)),
      panel(T('Без зарядного', 'Off the charger'), since),
      panel(null, h('div.toolbar', range), charts),
      panel(T('Расход и что было включено', 'The draw and what was on'), used),
      h('div.columns', where, who)));
  draw(); load();
  return {
    update(m) {
      latest = m;
      show();
      if (history) drawStretch();
      if (Date.now() - asked > 60000) load();
    },
    leave() { alive = false; },
  };
};

// -- own programs and ports ---------------------------------------------------

PAGES.apps = root => {
  const list = h('div', loading()), ports = h('div', loading());
  const name = h('input', { type: 'text', placeholder: T('имя: backup', 'name: backup'), maxlength: 32, 'aria-label': T('Имя программы', 'Program name') });
  const command = h('textarea', { rows: 3, placeholder: '/home/user/bin/my-server --port 8080', 'aria-label': T('Команда', 'Command') });
  const kind = h('select', { 'aria-label': T('Когда запускать', 'When to run'), onchange: () => shape() },
    h('option', { value: 'service' }, T('с включения, и держать запущенной', 'at boot, and keep it running')),
    h('option', { value: 'every' }, T('раз в несколько минут', 'every few minutes')),
    h('option', { value: 'calendar' }, T('по расписанию', 'at set times')));
  const every = h('input', { type: 'text', inputmode: 'numeric', value: '60', 'aria-label': T('Минут между запусками', 'Minutes between runs') });
  const calendar = h('input', { type: 'text', value: '*-*-* 03:00', 'aria-label': T('Расписание', 'Schedule') });
  const everyBox = h('span.row', every, T('минут', 'minutes'));
  const calendarBox = h('span.row', calendar, h('span.muted', T('каждую ночь в 3:00; «Mon *-*-* 09:00» по понедельникам (время телефона)', 'every night at 3:00; “Mon *-*-* 09:00” on Mondays (phone time)')));
  const shape = () => { everyBox.hidden = kind.value !== 'every'; calendarBox.hidden = kind.value !== 'calendar'; };
  const asRoot = h('input', { type: 'checkbox' });
  shape();

  const showLog = async app => {
    const text = await act('app_log', { name: app });
    if (text !== undefined) dialog(app, h('pre.mono', { style: 'max-height:60vh;overflow:auto' }, text || T('Пока пусто. Журнал виден с правами админа.', 'Empty so far. The journal needs admin rights.')), [{ label: T('Закрыть', 'Close'), value: () => true }], true);
  };
  const edit = r => {
    name.value = r.name; command.value = r.command; asRoot.checked = r.as_root;
    kind.value = r.kind === 'service' ? 'service' : r.every ? 'every' : 'calendar';
    if (r.every) every.value = r.every;
    if (r.calendar) calendar.value = r.calendar;
    shape(); name.focus();
  };
  const state = r => {
    const dot = (level, text) => h('span.state', h('span.dot' + level), text);
    if (r.kind === 'service') {
      if (r.active === 'active') return dot('.good', T('работает', 'running'));
      if (r.active === 'activating') return dot('.warn', T(`перезапускается, уже ${r.restarts} раз`, `restarting, ${r.restarts} times so far`));
      if (r.active === 'failed') return dot('.bad', T(`упала, код ${r.exit}`, `failed, code ${r.exit}`));
      return dot('', T('остановлена', 'stopped'));
    }
    if (r.result && r.result !== 'success') return dot('.bad', T(`последний запуск с ошибкой, код ${r.exit}`, `last run failed, code ${r.exit}`));
    return r.armed ? dot('.good', T('по расписанию', 'scheduled')) : dot('', T('выключена', 'off'));
  };
  const todo = (r, action, label) => h('button.small', { onclick: () => act('app_action', { name: r.name, action }, T('Готово', 'Done'), load) }, label);
  const loadApps = async () => {
    const rows = await act('apps', {});
    if (!rows) return;
    fill(list, rows.length ? table([T('Программа', 'Program'), T('Когда', 'When'), T('Состояние', 'State'), ''], rows.map(r => h('tr',
      h('td', h('div', r.name, r.as_root && [' ', h('span.tag', 'root')]), h('div.muted.mono', r.command.slice(0, 80))),
      h('td.muted', r.kind === 'service' ? T('постоянно', 'always') : r.every ? T(`каждые ${r.every} мин`, `every ${r.every} min`) : r.calendar, r.next && h('div', { style: 'font-size:12px' }, T('следующий: ', 'next: ') + r.next)),
      h('td', state(r)),
      h('td.actions',
        r.kind === 'timer' ? [todo(r, 'run', T('Запустить сейчас', 'Run now')), r.armed ? todo(r, 'stop', T('Выключить', 'Turn off')) : todo(r, 'start', T('Включить', 'Turn on'))]
          : r.active === 'active' || r.active === 'activating' ? [todo(r, 'restart', T('Перезапуск', 'Restart')), todo(r, 'stop', T('Стоп', 'Stop'))] : todo(r, 'start', T('Запуск', 'Start')),
        h('button.small', { onclick: () => showLog(r.name) }, T('Журнал', 'Log')),
        h('button.small', { onclick: () => edit(r) }, T('Изменить', 'Edit')),
        h('button.small.danger', { onclick: () => act('app_remove', { name: r.name }, T('Программа удалена', 'Program removed'), load) }, T('Удалить', 'Remove'))))))
      : h('p.muted', T('Пока ни одной. Добавь ниже: панель заведёт для неё службу на телефоне.', 'None yet. Add one below and the panel makes a service for it on the phone.')));
  };

  const askKeep = seconds => keepOrRevert(seconds, {
    title: T('Оставить порт открытым?', 'Keep the port open?'),
    hint: T('Проверь, что до программы можно достучаться. Вход панели по SSH проверится автоматически.', 'Check that the program can be reached. The panel’s own SSH sign-in is checked automatically.'),
    keep: 'port_confirm', revert: 'port_revert', after: () => loadPorts(),
  });
  const port = h('input', { type: 'text', inputmode: 'numeric', placeholder: T('порт', 'port'), maxlength: 5, 'aria-label': T('Порт', 'Port') });
  const proto = h('select', { 'aria-label': T('Протокол', 'Protocol') }, h('option', 'tcp'), h('option', 'udp'));
  const from = h('input', { type: 'text', placeholder: T('отовсюду, или 192.0.2.0/24', 'anywhere, or 192.0.2.0/24'), 'aria-label': T('Откуда пускать', 'Allowed from') });
  const label = h('input', { type: 'text', placeholder: T('зачем', 'what for'), maxlength: 40, 'aria-label': T('Зачем', 'What for') });
  const loadPorts = async () => {
    const p = await act('ports', {});
    if (!p) return;
    const heard = rule => [...new Set(p.listening.filter(l => l.proto.startsWith(rule.proto) && l.address.endsWith(':' + rule.port)).map(l => l.process || T('есть, имя видно админу', 'yes, admin sees the name')))].join(', ');
    const where = r => (r.from ? r.from.replace(/"/g, '').replace('ip saddr ', '').replace('iifname ', T('через ', 'via ')) : T('отовсюду', 'anywhere'));
    fill(ports,
      !p.active && h('p.bad-text', T('Файрвол выключен: открыты все порты, правила ниже не действуют.', 'The firewall is off: every port is open and the rules below do nothing.')),
      table([T('Порт', 'Port'), T('Откуда', 'From'), T('Зачем', 'What for'), T('Кто слушает', 'Listening'), ''], p.rules.map(r => h('tr',
        h('td.mono', r.proto + ' ' + r.port), h('td.muted', where(r)),
        h('td', r.comment, ' ', r.ours && h('span.tag', T('открыто панелью', 'opened by the panel'))), h('td.muted', heard(r) || '–'),
        h('td.actions', r.ours && h('button.small.danger', { onclick: () => act('port_close', { proto: r.proto, port: r.port }, T('Порт закрыт', 'Port closed'), loadPorts) }, T('Закрыть', 'Close')))))),
      h('p.muted', { style: 'margin-top:10px' }, T('По USB-кабелю телефон и так принимает всё. Остальное, чего нет в списке, закрыто.', 'Over the USB cable the phone accepts everything anyway. What is not listed is closed.')));
    if (p.pending != null) askKeep(p.pending);
  };
  const load = () => { loadApps(); loadPorts(); };

  fill(root, head(T('Мои программы', 'My programs'), T('Свои программы, которые телефон запускает сам, и порты, по которым до них можно достучаться. Изменения требуют прав администратора.', 'Your own programs the phone runs by itself, and the ports they can be reached on. Changes need administrator rights.')),
    h('div.stack',
      panel(T('Программы', 'Programs'), list,
        h('form.stack', { style: 'margin-top:16px', onsubmit: e => {
          e.preventDefault();
          act('app_save', { name: name.value.trim(), command: command.value, as_root: asRoot.checked, kind: kind.value === 'service' ? 'service' : 'timer', every: kind.value === 'every' ? every.value.trim() : '', calendar: kind.value === 'calendar' ? calendar.value.trim() : '' },
            T('Программа записана и запущена', 'Saved and started'), () => { name.value = command.value = ''; asRoot.checked = false; return loadApps(); });
        } },
          h('div.row', name, kind, everyBox, calendarBox), command,
          h('div.row', h('label.check', asRoot, T('с правами root', 'as root')), h('button.primary', T('Сохранить и запустить', 'Save and start'))))),
      panel(T('Открытые порты', 'Open ports'), ports,
        h('form.row', { style: 'margin-top:14px', onsubmit: e => {
          e.preventDefault();
          act('port_open', { port: port.value.trim(), proto: proto.value, from: from.value.trim(), label: label.value.trim() }, null, r => { port.value = label.value = ''; askKeep(r.pending); });
        } }, port, proto, from, label, h('button', T('Открыть порт', 'Open the port'))))));
  load();
};

// -- camera -------------------------------------------------------------------

// Fetched pictures stay in this tab's memory until the sign-in ends: the small ones and the last few full ones.
// `taking` is when the shot this tab asked for began, `done` belongs to the camera page on screen.
const album = { list: null, small: new Map(), full: new Map(), taking: null, done: null };
function forgetAlbum() {
  album.list = album.taking = null;
  album.small.clear();
  album.full.clear();
}
// a replaced or still half-copied picture is another one
const photoKey = p => `${p.name}/${p.time}/${p.size}`;
const asImage = jpeg => 'data:image/jpeg;base64,' + jpeg;
const lostLink = message => /not connected|connection lost|did not answer|fetch/i.test(message);
const cameraSays = e => ({
  'a picture is being taken already': T('Телефон уже снимает, подождите', 'The phone is already taking a picture'),
  'the camera program is not installed': T('На телефоне нет программы съёмки', 'The phone has no camera program'),
  'the camera gave no frames': T('Камера не отдала кадры. Попробуйте ещё раз; если повторится, перезагрузите телефон.', 'The camera gave no frames. Try again; if it repeats, reboot the phone.'),
  'camera driver did not start': T('Драйвер камеры не запустился', 'The camera driver did not start'),
  'processing failed': T('Кадры сняты, но обработка не удалась', 'The frames are there, but processing failed'),
  'the picture cannot be read': T('Файл не читается как снимок', 'The file cannot be read as a picture'),
  'no such photo': T('Такого снимка на телефоне уже нет', 'That photo is no longer on the phone'),
  'the phone is not connected': T('Нет связи с телефоном', 'The phone is not connected'),
  'connection lost': T('Связь с телефоном прервалась', 'The link to the phone dropped'),
  'the phone did not answer in time': T('Телефон не ответил вовремя', 'The phone did not answer in time'),
}[e] || e);
const dayName = time => {
  const date = new Date(time * 1000), today = new Date();
  const midnight = d => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
  const ago = Math.round((midnight(today) - midnight(date)) / 86400000);
  if (ago === 0) return T('Сегодня', 'Today');
  if (ago === 1) return T('Вчера', 'Yesterday');
  return date.toLocaleDateString(lang, { day: 'numeric', month: 'long', year: date.getFullYear() === today.getFullYear() ? undefined : 'numeric' });
};
const fullWhen = time => new Date(time * 1000).toLocaleString(lang, { day: 'numeric', month: 'long', year: 'numeric', hour: '2-digit', minute: '2-digit', second: '2-digit' });
// Only what changed is touched: pictures stay loaded, focus and the scroll position stay where they are.
const arrange = (box, nodes) => {
  for (const old of [...box.children]) if (!nodes.includes(old)) old.remove();
  nodes.forEach((node, i) => { if (box.children[i] !== node) box.insertBefore(node, box.children[i] || null); });
};

// One picture over the whole window. It is a history entry of its own, so that Back closes it.
function photoViewer({ photos, label, remove, closed }) {
  let name = null, at = 0, zoomed = false, later = null, fetching = false, failed = null, leaving = false, press = null, dragged = false;
  const photo = () => photos()[at];
  const img = h('img', { draggable: 'false' });
  const stage = h('div.stage', img);
  const title = h('strong'), about = h('span.muted'), note = h('div.vnote', { role: 'status' });
  const zoom = h('button', { onclick: () => zoomTo(!zoomed), 'aria-label': T('Настоящий размер', 'Actual size'), 'aria-pressed': 'false' }, '1:1');
  const save = h('button', { onclick: () => download() }, T('Скачать', 'Download'));
  const drop = h('button.danger', { onclick: () => remove(name) }, T('Удалить', 'Delete'));
  const shut = h('button', { onclick: () => close(), 'aria-label': T('Закрыть', 'Close') }, '✕');
  const newer = h('button.turn.newer', { onclick: () => step(-1), 'aria-label': T('Новее', 'Newer') }, '‹');
  const older = h('button.turn.older', { onclick: () => step(1), 'aria-label': T('Старее', 'Older') }, '›');
  const box = h('dialog.viewer', { 'aria-label': T('Просмотр снимка', 'Photo viewer') },
    h('header', h('div.grow', { 'aria-live': 'polite' }, title, about), h('div.row', zoom, save, drop, shut)),
    h('div.frame', stage, newer, older, note));
  // not `disabled`: a button keeps the focus while the next picture is on its way
  const able = (button, yes) => button.setAttribute('aria-disabled', String(!yes));

  function paint() {
    const p = photo(), key = photoKey(p), full = album.full.get(key), src = full || album.small.get(key);
    if (!src) img.removeAttribute('src');
    else if (img.getAttribute('src') !== src) img.src = src;
    img.alt = T('Снимок ', 'Photo ') + fullWhen(p.time);
    title.textContent = fullWhen(p.time);
    about.textContent = [bytes(p.size), p.width && `${p.width}×${p.height}`, label(p), p.name].filter(Boolean).join(' · ');
    able(zoom, full); able(save, full); able(newer, at > 0); able(older, at < photos().length - 1);
    const problem = !full && failed && failed.key === key;
    const says = full ? '' : problem ? failed.text : T('Загружаю снимок…', 'Loading the photo…');
    if (note.dataset.says !== says) {
      note.dataset.says = says;
      fill(note, says || null, problem && h('button.small', { onclick: () => { failed = null; shut.focus(); paint(); getFull(); } }, T('Повторить', 'Retry')));
    }
  }

  // One full picture on the way at a time, the phone cannot take a request back; then the one shown by then.
  async function getFull() {
    if (fetching) return;
    fetching = true;
    for (let p; name && (p = photo()) && !album.full.has(photoKey(p)) && !(failed && failed.key === photoKey(p));) {
      const key = photoKey(p);
      try {
        album.full.set(key, asImage((await call('camera_photo', { name: p.name })).jpeg));
        for (const old of [...album.full.keys()].slice(0, -3)) album.full.delete(old);
      } catch (e) {
        failed = { key, text: cameraSays(e.message) };
      }
      if (name) paint();
    }
    fetching = false;
  }

  // Actual size: one pixel of the picture on one of the screen, the point given in the middle.
  function zoomTo(on, [x, y] = [.5, .5]) {
    if (on && !(name && album.full.has(photoKey(photo())))) return;
    zoomed = on;
    stage.classList.toggle('zoomed', on);
    zoom.setAttribute('aria-pressed', String(on));
    img.style.width = on ? (photo().width || img.naturalWidth) / devicePixelRatio + 'px' : '';
    if (on) stage.scrollTo(img.clientWidth * x - stage.clientWidth / 2, img.clientHeight * y - stage.clientHeight / 2);
  }

  function show(wanted) {
    at = photos().findIndex(p => p.name === wanted);
    name = wanted;
    failed = null;
    if (!box.isConnected) {
      document.body.append(box);
      box.append($('toasts')); // above the backdrop, or nobody sees them
      box.showModal();
      document.documentElement.classList.add('viewing');
      shut.focus();
    }
    zoomTo(false); paint(); getFull();
  }

  function hide() {
    if (!name) return;
    const last = name;
    name = null;
    clearTimeout(later);
    zoomTo(false);
    img.removeAttribute('src');
    document.body.append($('toasts'));
    box.close();
    box.remove();
    document.documentElement.classList.remove('viewing');
    closed(last);
  }

  function close() {
    if (name && !leaving) { leaving = true; history.back(); }
  }

  function step(by) {
    if (!name || !photos()[at + by]) return;
    at += by;
    name = photo().name;
    failed = null;
    history.replaceState({ photo: name }, '');
    zoomTo(false); paint();
    // flicking through does not fetch every picture on the way
    clearTimeout(later);
    later = setTimeout(getFull, 300);
  }

  function download() {
    const data = name && album.full.get(photoKey(photo()));
    if (!data) return;
    const url = URL.createObjectURL(new Blob([Uint8Array.from(atob(data.slice(data.indexOf(',') + 1)), c => c.charCodeAt(0))], { type: 'image/jpeg' }));
    h('a', { href: url, download: name }).click();
    setTimeout(() => URL.revokeObjectURL(url), 10000);
  }

  const keys = e => {
    const arrow = { ArrowLeft: [-1, 0], ArrowRight: [1, 0], ArrowUp: [0, -1], ArrowDown: [0, 1] }[e.key];
    // a question asked on top of the picture has the keys to itself
    if (!name || !arrow || e.altKey || e.ctrlKey || e.metaKey || document.querySelector('dialog[open]:not(.viewer)')) return;
    e.preventDefault();
    if (zoomed) stage.scrollBy(arrow[0] * 120, arrow[1] * 120);
    else if (arrow[0]) step(arrow[0]);
  };
  const back = e => {
    leaving = false;
    const wanted = e.state && e.state.photo;
    if (wanted && photos().some(p => p.name === wanted)) show(wanted);
    else hide();
  };
  document.addEventListener('keydown', keys);
  addEventListener('popstate', back);
  // Escape; a browser that will not be refused closes the dialog, and history follows
  box.addEventListener('cancel', e => { e.preventDefault(); close(); });
  box.addEventListener('close', () => { if (name && !box.open) close(); });

  stage.addEventListener('pointerdown', e => {
    dragged = false;
    press = e.isPrimary && e.button === 0 ? { x: e.clientX, y: e.clientY, left: stage.scrollLeft, top: stage.scrollTop, mouse: e.pointerType === 'mouse' } : null;
    // the mouse drags the picture, not the scroll bars beside it
    if (press && zoomed && press.mouse && e.target === img) { press.drags = true; e.preventDefault(); stage.setPointerCapture(e.pointerId); }
  });
  stage.addEventListener('pointermove', e => {
    if (!press) return;
    const dx = e.clientX - press.x, dy = e.clientY - press.y;
    if (Math.hypot(dx, dy) > 8) dragged = true;
    // a finger pans by itself, a mouse is helped
    if (press.drags) stage.scrollTo(press.left - dx, press.top - dy);
  });
  stage.addEventListener('pointerup', e => {
    if (!press) return;
    const dx = e.clientX - press.x, dy = e.clientY - press.y, swipe = !press.mouse && !zoomed && Math.abs(dx) > 50 && Math.abs(dx) > 1.5 * Math.abs(dy);
    press = null;
    // with the page pinched larger a finger moves about it instead
    if (swipe && !(window.visualViewport && visualViewport.scale > 1.05)) step(dx < 0 ? 1 : -1);
  });
  stage.addEventListener('pointercancel', () => { press = null; });
  stage.addEventListener('click', e => {
    if (dragged || !name) return;
    if (zoomed) return zoomTo(false);
    // the picture sits in the middle of its element, with bars beside it
    const r = img.getBoundingClientRect(), shape = img.naturalWidth / img.naturalHeight;
    const width = Math.min(r.width, r.height * shape), height = width / shape;
    const x = (e.clientX - r.left - (r.width - width) / 2) / width, y = (e.clientY - r.top - (r.height - height) / 2) / height;
    if (x >= 0 && x <= 1 && y >= 0 && y <= 1) zoomTo(true, [x, y]);
  });

  return {
    get name() { return name; },
    open(wanted) { history.pushState({ photo: wanted }, ''); show(wanted); },
    // the list has changed: the picture may have moved in it, or be gone
    sync() {
      if (!name) return;
      const found = photos().findIndex(p => p.name === name);
      if (found < 0) {
        if (!photos().length) return close();
        at = Math.min(at, photos().length - 1);
        name = photo().name;
        history.replaceState({ photo: name }, '');
        zoomTo(false);
      } else at = found;
      paint(); getFull();
    },
    leave() {
      document.removeEventListener('keydown', keys);
      removeEventListener('popstate', back);
      hide();
    },
  };
}

PAGES.camera = root => {
  const shoot = h('button.primary', { onclick: () => take() }, T('Снять', 'Take a photo'));
  const buttons = h('div.row', shoot);
  const modeBox = h('div'), lampBox = h('div'), note = h('div'), wall = h('div.wall');
  const seconds = h('span', { 'aria-hidden': 'true' });
  const coming = h('div.shot.coming', h('div', h('span', T('Снимаю…', 'Taking…')), ' ', seconds));
  const tiles = new Map(), days = new Map(), near = new Set();
  let ways = '[]', modeShown = null, lampShown = null, gone = false, asked = 0, pending = 0, busy = 0, clock = null;
  // these come from a mode, not from a button: they are not among the ways
  const way = p => /-hdr\.jpg$/.test(p.name) ? 'HDR' : /-mixed\.jpg$/.test(p.name) ? T('Разная выдержка', 'Mixed exposures')
    : ((album.list.ways || []).find(w => p.name.endsWith('-' + w.id + '.jpg')) || { label: '' }).label;

  const view = photoViewer({
    // Forward can ask for a picture before the first listing is here
    photos: () => (album.list ? album.list.photos : []),
    label: way,
    remove: name => act('camera_delete', { name }, T('Снимок удалён', 'Photo deleted'), () => {
      if (!album.list) return;
      album.list = { ...album.list, photos: album.list.photos.filter(p => p.name !== name) };
      if (!gone) { render(); load(); }
    }),
    closed: name => {
      if (gone) return;
      const tile = [...tiles.values()].find(t => t.photo === name);
      if (tile) { tile.open.focus({ preventScroll: true }); tile.scrollIntoView({ block: 'nearest' }); }
      pump();
    },
  });

  // Small pictures: only those near the screen, two at a time, none under an open one. The link to the phone
  // carries everything else too.
  const watch = new IntersectionObserver(seen => {
    for (const e of seen) e.isIntersecting ? near.add(e.target) : near.delete(e.target);
    pump();
  }, { rootMargin: '300px 0px' });
  function pump() {
    while (!gone && !view.name && busy < 2 && near.size) {
      const tile = near.values().next().value;
      near.delete(tile);
      watch.unobserve(tile);
      busy++;
      fetchSmall(tile).finally(() => { busy--; pump(); });
    }
  }
  async function fetchSmall(tile) {
    try {
      const { jpeg } = await call('camera_thumb', { name: tile.photo });
      album.small.set(tile.key, asImage(jpeg));
      tile.img.src = asImage(jpeg);
    } catch (e) {
      if (!gone) trouble(tile, e.message);
    }
  }
  // A picture that did not come says so. A lost link is tried again with the next listing; anything else once more
  // (the file may have been half copied), then only when asked.
  function trouble(tile, message) {
    tile.lost = lostLink(message);
    if (!tile.lost) tile.tries++;
    tile.append(h('div.trouble', h('span', T('Не загрузилось', 'Did not load')),
      h('button.small', { title: cameraSays(message), onclick: () => { tile.open.focus(); again(tile); } }, T('Повторить', 'Retry'))));
  }
  // watched anew: the observer then says at once whether it is near
  function again(tile) {
    tile.querySelector('.trouble').remove();
    watch.observe(tile);
  }

  const shape = (node, p) => node.style.setProperty('--ar', p && p.width ? (p.width / p.height).toFixed(4) : '1.3333');
  function tileFor(p) {
    const key = photoKey(p);
    if (tiles.has(key)) return tiles.get(key);
    const img = h('img', { alt: '' }), mark = /-sabre\.jpg$/.test(p.name) ? 'Sabre' : /-hdr\.jpg$/.test(p.name) ? 'HDR' : /-mixed\.jpg$/.test(p.name) ? T('Выдержка', 'Mixed') : '';
    const open = h('button.open', {
      'aria-label': [T('Снимок ', 'Photo ') + fullWhen(p.time), bytes(p.size), mark].filter(Boolean).join(', '),
      onclick: () => view.open(p.name),
    }, img);
    const tile = h('div.shot', open, mark && h('span.mark', { 'aria-hidden': 'true' }, mark));
    Object.assign(tile, { key, photo: p.name, img, open, tries: 0, lost: false });
    shape(tile, p);
    if (album.small.has(key)) img.src = album.small.get(key);
    else watch.observe(tile);
    tiles.set(key, tile);
    return tile;
  }

  function render() {
    const c = album.list;
    for (const b of buttons.children) b.disabled = !!album.taking || !(c && c.installed);
    if (album.taking && !clock) {
      const count = () => { seconds.textContent = Math.round((Date.now() - album.taking) / 1000) + T(' с', ' s'); };
      count();
      clock = setInterval(() => album.taking && count(), 1000);
    } else if (!album.taking) {
      clearInterval(clock);
      clock = null;
    }
    if (!c) return;
    if (JSON.stringify(c.ways || []) !== ways) {
      ways = JSON.stringify(c.ways || []);
      fill(buttons, shoot, (c.ways || []).map(w => {
        const b = h('button', { onclick: () => take(w), disabled: !!album.taking || !c.installed }, w.id === 'light' ? T('Снять со вспышкой', 'Take with the flash') : T('Снять с ', 'Take with ') + w.label);
        return b;
      }));
    }
    if (c.mode && c.mode !== modeShown) {
      modeShown = c.mode;
      const choice = h('select', { 'aria-label': T('Режим съёмки', 'Shooting mode'), onchange: async e => {
        modeShown = null; // drawn again from what the phone says, also after a refusal
        await act('camera_mode', { mode: e.target.value }, T('Подействует со следующего открытия камеры', 'Takes effect when the camera is next opened'));
        if (!gone) load();
      } },
      [['plain', T('обычный', 'ordinary')], ['sabre', 'Sabre'], ['hdr', 'HDR'], ['mixed', T('разная выдержка', 'mixed exposures')]]
        .map(([id, name]) => h('option', { value: id, selected: id === c.mode }, name)));
      fill(modeBox, h('label.row', { style: 'margin-top:12px' }, h('span', T('Режим съёмки', 'Shooting mode')), choice),
        h('p.muted', { style: 'margin-top:6px' }, {
          plain: T('Все кадры с одной выдержкой. Действует на кнопку «Снять» и клавиши телефона.', 'All frames exposed alike. Holds for “Take a photo” and the phone’s own keys.'),
          sabre: T('Sabre склеивает кадры на графическом чипе: чище края и меньше зерна. Действует на кнопку «Снять» и клавиши телефона.',
            'Sabre merges the frames on the graphics chip: cleaner edges and less grain. Holds for “Take a photo” and the phone’s own keys.'),
          hdr: T('Для яркого окна или лампы в кадре: окно берётся из трёх очень коротких кадров, остальное из обычных. Обработка дольше примерно на 15 секунд. Действует на кнопку «Снять» и клавиши телефона.',
            'For a bright window or lamp in the picture: it is taken from three very short frames, the rest from ordinary ones. Processing takes about 15 seconds longer. Holds for “Take a photo” and the phone’s own keys.'),
          mixed: T('Три последних кадра длиннее остальных: тени чуть чище. Яркое окно этот режим не спасает, для него есть HDR. Действует на кнопку «Снять» и клавиши телефона.',
            'The last three frames are longer than the rest: slightly cleaner shadows. It does not save a bright window, HDR does. Holds for “Take a photo” and the phone’s own keys.'),
        }[c.mode]));
    }
    if (c.lamp && c.lamp !== lampShown) {
      lampShown = c.lamp;
      const choice = h('select', { 'aria-label': T('Лампа в темноте', 'Lamp in the dark'), onchange: async e => {
        lampShown = null; // drawn again from what the phone says, also after a refusal
        await act('camera_lamp', { lamp: e.target.value }, T('Подействует со следующего снимка', 'Takes effect with the next picture'));
        if (!gone) load();
      } },
      [['off', T('не включать', 'stays off')], ['focus', T('только для наводки', 'only to focus')], ['picture', T('на весь снимок', 'through the picture')]]
        .map(([id, name]) => h('option', { value: id, selected: id === c.lamp }, name)));
      fill(lampBox, h('label.row', { style: 'margin-top:12px' }, h('span', T('Лампа в темноте', 'Lamp in the dark')), choice),
        h('p.muted', { style: 'margin-top:6px' }, T('Действует и для клавиш телефона. Помогает навестись на близкий предмет, снимок выходит на несколько секунд позже. Через оконное стекло не включайте: лампа отразится в нём.',
          'Holds for the phone’s own keys too. Helps to focus on something near, the picture comes a few seconds later. Leave it off behind a window: the pane reflects it.')));
    }
    const there = new Set(c.photos.map(photoKey));
    for (const [key, tile] of tiles) {
      if (there.has(key)) continue;
      watch.unobserve(tile);
      near.delete(tile);
      tiles.delete(key);
      album.small.delete(key);
    }
    // by day, newest first; a picture being taken stands before them all
    const groups = new Map();
    const add = (time, node) => { const day = dayName(time); if (!groups.has(day)) groups.set(day, []); groups.get(day).push(node); };
    if (album.taking) {
      shape(coming, c.photos[0]);
      add(album.taking / 1000, coming);
    }
    for (const p of c.photos) add(p.time, tileFor(p));
    arrange(wall, [...groups].map(([day, nodes]) => {
      if (!days.has(day)) days.set(day, h('section', h('h2', day), h('div.shots')));
      arrange(days.get(day).lastChild, nodes);
      return days.get(day);
    }));
    fill(note, !c.installed && h('p.muted', T('На телефоне нет программы съёмки. Своя кладётся в /opt/phone-camera/photo.sh: что она должна делать, написано в README панели.',
      'The phone has no camera program. Put one at /opt/phone-camera/photo.sh; the panel’s README says what it has to do.')),
      c.installed && !c.photos.length && !album.taking && h('div.panel.nothing', h('h2', T('Снимков пока нет', 'No photos yet')),
        h('p.muted', T('Первый сделает кнопка «Снять». Снимки с клавиш телефона появляются здесь сами.', '“Take a photo” makes the first one. Pictures taken with the phone’s own keys turn up here by themselves.'))));
    view.sync();
  }

  // Only the answer to the last question counts: one asked before a delete would bring the photo back.
  async function load() {
    const turn = ++asked;
    pending++;
    try {
      const c = await call('camera');
      if (gone || turn !== asked) return;
      album.list = c;
      render();
      for (const tile of tiles.values()) if (tile.querySelector('.trouble') && (tile.lost || tile.tries < 2)) again(tile);
    } catch (e) {
      if (gone || turn !== asked) return;
      render();
      if (!album.list) fill(note, h('p.bad-text', cameraSays(e.message)), h('button', { onclick: () => { fill(note, loading()); load(); } }, T('Повторить', 'Retry')));
    } finally {
      pending--;
    }
  }

  async function take(w) {
    album.taking = Date.now();
    render();
    try {
      const r = await call('camera_shoot', w ? { way: w.id } : {});
      if (w && !r.name.endsWith('-' + w.id + '.jpg')) toast(w.label + T(' не сработал, это обычный снимок', ' did not work, this is an ordinary photo'), true);
    } catch (e) {
      if (e.message !== 'cancelled' && !(e instanceof Unauthorised)) toast(cameraSays(e.message), true);
    }
    album.taking = null;
    // the placeholder stays until the new list is here, on this page or the one opened since
    if (album.done) album.done();
  }

  // pictures taken with the phone's keys turn up by themselves, while somebody is looking
  const look = () => { if (!document.hidden && !pending) load(); };
  const timer = setInterval(look, 10000);
  document.addEventListener('visibilitychange', look);
  album.done = load;
  // a reload with a picture open leaves its history entry behind
  if (history.state && history.state.photo) history.back();

  fill(root, h('div.row.spread.pagehead', h('div', h('h1', T('Камера', 'Camera')), h('p.muted', T('Снимок занимает 15–30 секунд, в темноте дольше; всё это время телефону нужно лежать неподвижно. Нужны права админа.', 'A photo takes 15 to 30 seconds, longer in the dark; the phone has to keep still meanwhile. Needs administrator rights.'))), buttons),
    modeBox, lampBox, note, wall);
  if (album.list) render();
  else { fill(note, loading()); render(); }
  load();
  return {
    leave() {
      gone = true;
      album.done = null;
      clearInterval(timer);
      clearInterval(clock);
      document.removeEventListener('visibilitychange', look);
      watch.disconnect();
      view.leave();
    },
  };
};

// -- navigation ---------------------------------------------------------------

const ICONS = {
  overview: 'M4 4h7v7H4zM13 4h7v4h-7zM13 11h7v9h-7zM4 14h7v6H4z',
  hardware: 'M7 7h10v10H7zM10 3v4M14 3v4M10 17v4M14 17v4M3 10h4M3 14h4M17 10h4M17 14h4',
  camera: 'M4 7h4l2-3h4l2 3h4v12H4zM12 9.5a3.5 3.5 0 1 0 0 7 3.5 3.5 0 0 0 0-7z',
  battery: 'M3 8h15v8H3zM21 11v2M6 11v2M9 11v2',
  apps: 'M12 3l8 4.5v9L12 21l-8-4.5v-9zM4 7.5l8 4.5 8-4.5M12 12v9',
  network: 'M2 9a15 15 0 0 1 20 0M5 13a10 10 0 0 1 14 0M8.5 16.5a5 5 0 0 1 7 0M12 20h.01',
  mobile: 'M4 20v-3M9 20v-7M14 20V9M19 20V4',
  ssh: 'M14.5 3.5a6 6 0 1 0 0 12 6 6 0 0 0 0-12zM10.3 13.7L3 21M6 18l2.5 2.5M16.5 8h.01',
  services: 'M4 5h16v5H4zM4 14h16v5H4zM7 7.5h.01M7 16.5h.01',
  processes: 'M3 12h4l3-8 4 16 3-8h4',
  logs: 'M5 4h14v16H5zM8 8h8M8 12h8M8 16h5',
  console: 'M3 5h18v14H3zM7 9l3 3-3 3M13 15h4',
  kernel: 'M4 6h10M18 6h2M4 12h3M11 12h9M4 18h12M20 18h0M16 4v4M9 10v4M18 16v4',
  system: 'M12 8a4 4 0 1 0 0 8 4 4 0 0 0 0-8zM12 2v3M12 19v3M2 12h3M19 12h3M5 5l2 2M17 17l2 2M19 5l-2 2M7 17l-2 2',
};
const NAMES = () => ({
  overview: T('Обзор', 'Overview'), hardware: T('Железо', 'Hardware'), battery: T('Батарея', 'Battery'), camera: T('Камера', 'Camera'), network: T('Сеть', 'Network'), mobile: T('Сотовая связь', 'Mobile network'), ssh: 'SSH', services: T('Службы', 'Services'), apps: T('Мои программы', 'My programs'),
  processes: T('Процессы', 'Processes'), logs: T('Журнал', 'Logs'), console: T('Консоль', 'Console'), kernel: T('Ядро', 'Kernel'), system: T('Система', 'System'),
});

function nav() {
  const info = live.state && live.state.info;
  fill($('nav'), h('div.brand', info ? info.model : 'Phone panel', h('small', info ? info.hostname : '')),
    Object.entries(NAMES()).map(([key, name]) => h('a', { href: '#' + key, 'aria-current': current() === key ? 'page' : null },
      svg('svg', { viewBox: '0 0 24 24', fill: 'none', stroke: 'currentColor', 'stroke-width': 1.7, 'stroke-linecap': 'round', 'stroke-linejoin': 'round', 'aria-hidden': 'true' }, svg('path', { d: ICONS[key] })),
      h('span', name))));
  const active = $('nav').querySelector('[aria-current]');
  if (active) active.scrollIntoView({ block: 'nearest', inline: 'nearest' });
}
const current = () => (location.hash.slice(1) in ICONS ? location.hash.slice(1) : 'overview');

function route() {
  if (locked) return;
  if (page && page.leave) page.leave();
  tip.hide();
  document.documentElement.lang = lang;
  nav();
  const root = h('div');
  fill($('page'), root);
  page = PAGES[current()](root) || {};
  if (page.update && live.state && live.state.metrics) page.update(live.state.metrics, live.state);
}

async function start() {
  if (store.get('theme')) document.documentElement.dataset.theme = store.get('theme');
  addEventListener('hashchange', route);
  await tick();
  // The brand and "about" need the phone's details, which may arrive a moment later.
  for (let i = 0; i < 10 && !locked && live.state && !live.state.info; i++) await new Promise(r => setTimeout(r, 1000));
  route();
}
start();
