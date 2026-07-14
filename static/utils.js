// ─────────────────────────────────────────────────────
// Utilities
// ─────────────────────────────────────────────────────
export function slugify(s) {
  return s.toLowerCase().replaceAll(/[^a-z0-9]+/g, '_').replaceAll(/(?:^_|_$)/g, '');
}

export function clamp(value, min, max) {
  return Math.min(max, Math.max(min, value));
}

export function esc(s) {
  return String(s)
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;');
}

export function fuzzyMatch(a, b) {
  const na = a.toLowerCase().replaceAll(/[^a-z0-9]/g, '');
  const nb = b.toLowerCase().replaceAll(/[^a-z0-9]/g, '');
  return na.includes(nb) || nb.includes(na);
}

export function flashInput(el) {
  el.classList.add('flash');
  setTimeout(() => el.classList.remove('flash'), 800);
}

export function show(id) { 
  document.getElementById(id)?.classList.remove('hidden'); 
}

export function hide(id) { 
  document.getElementById(id)?.classList.add('hidden'); 
}

let toastTimer = null;
export function toast(msg, duration = 2800) {
  const el = document.getElementById('toast');
  el.textContent = msg;
  el.classList.remove('hidden');
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.classList.add('hidden'), duration);
}

// ─────────────────────────────────────────────────────
// Markdown → HTML (inline renderer)
// ─────────────────────────────────────────────────────
export function md2html(text) {
  const lines  = text.split('\n');
  const parts  = [];
  let inTable  = false;
  let inList   = false;

  const closeTable = () => {
    if (inTable) {
      parts.push('</table>');
      inTable = false;
    }
  };
  const closeList  = () => {
    if (inList) {
      parts.push('</ul>');
      inList = false;
    }
  };
  const closeBlocks = () => {
    closeTable();
    closeList();
  };

  const lineHandlers = [
    [/^#### /, (line) => { closeBlocks(); parts.push(`<h4>${inlineFormat(line.slice(5))}</h4>`); }],
    [/^### /, (line) => { closeBlocks(); parts.push(`<h3>${inlineFormat(line.slice(4))}</h3>`); }],
    [/^## /, (line) => { closeBlocks(); parts.push(`<h2>${inlineFormat(line.slice(3))}</h2>`); }],
    [/^# /, (line) => { closeBlocks(); parts.push(`<h1>${inlineFormat(line.slice(2))}</h1>`); }],
    [/^\|/, (line) => {
      closeList();
      if (!inTable) {
        parts.push('<table>');
        inTable = true;
      }
      if (!/^\|[-:\s|]+\|/.test(line)) {
        const cells = line.split('|').slice(1, -1)
          .map(c => `<td>${inlineFormat(c.trim())}</td>`).join('');
        parts.push(`<tr>${cells}</tr>`);
      }
    }],
    [/^[-*]\s/, (line) => {
      closeTable();
      if (!inList) {
        parts.push('<ul>');
        inList = true;
      }
      parts.push(`<li>${inlineFormat(line.slice(2))}</li>`);
    }],
  ];

  for (const line of lines) {
    const handler = lineHandlers.find(([regex]) => regex.test(line));
    if (handler) {
      handler[1](line);
    } else if (line.trim().startsWith('---')) {
      closeBlocks();
      parts.push('<hr>');
    } else if (line.trim() === '') {
      closeBlocks();
      parts.push('<br>');
    } else {
      closeBlocks();
      parts.push(`<p>${inlineFormat(line)}</p>`);
    }
  }
  closeTable(); closeList();
  return parts.join('');
}

// ─────────────────────────────────────────────────────
// Wrap h2/h3 sections in collapsible <details> blocks
// ─────────────────────────────────────────────────────
export function wrapResultsSections(html) {
  const parser = new DOMParser();
  const doc = parser.parseFromString(`<div>${html}</div>`, 'text/html');
  const nodes = Array.from(doc.body.firstChild.childNodes);

  const root = document.createElement('div');
  let h2Details = null;
  let h3Details = null;

  const currentTarget = () => h3Details ?? h2Details ?? root;

  const makeDetails = (cls, open = true) => {
    const el = document.createElement('details');
    el.className = cls;
    if (open) el.open = true;
    return el;
  };
  const makeSummary = (cls, innerHTML) => {
    const el = document.createElement('summary');
    el.className = `results-section-summary ${cls}`;
    el.innerHTML = innerHTML;
    return el;
  };

  for (const node of nodes) {
    const tag = node.tagName?.toLowerCase();
    if (tag === 'h2') {
      h3Details = null;
      if (h2Details) root.appendChild(h2Details);
      h2Details = makeDetails('results-section');
      h2Details.appendChild(makeSummary('results-section-h2', node.innerHTML));
    } else if (tag === 'h3') {
      h3Details = makeDetails('results-section-sub');
      h3Details.appendChild(makeSummary('results-section-h3', node.innerHTML));
      (h2Details ?? root).appendChild(h3Details);
    } else {
      currentTarget().appendChild(node.cloneNode(true));
    }
  }
  if (h2Details) root.appendChild(h2Details);

  return root.innerHTML;
}

function inlineFormat(s) {
  return esc(s)
    .replaceAll(/\*\*(.+?)\*\*/g, '<strong>$1</strong>')
    .replaceAll(/\*(.+?)\*/g,     '<em>$1</em>')
    .replaceAll(/`(.+?)`/g,       '<code>$1</code>')
    .replaceAll('✅', '<span style="color:var(--success)">✅</span>')
    .replaceAll('⚠️', '<span style="color:var(--warning)">⚠️</span>')
    .replaceAll('❌', '<span style="color:var(--danger)">❌</span>');
}

// ─────────────────────────────────────────────────────
// Card ID utilities
// ─────────────────────────────────────────────────────
export function cardIdFor(kind, id) {
  return `${kind}:${id}`;
}

export function flashCard(el) {
  if (!el) return;
  el.classList.remove('flash-card');
  // Force reflow so re-add re-triggers the transition.
  el.getBoundingClientRect();
  el.classList.add('flash-card');
  if (el._flashTimer) clearTimeout(el._flashTimer);
  el._flashTimer = setTimeout(() => {
    el.classList.remove('flash-card');
    el._flashTimer = null;
  }, 800);
}
