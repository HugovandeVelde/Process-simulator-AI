import { state, uid, DAYS, HOURS_24, MINUTES_60 } from './state.js?v=token-usage-1';
import { esc } from './utils.js?v=token-usage-1';

// ─────────────────────────────────────────────────────
// Timetables
// ─────────────────────────────────────────────────────
function refreshResourcesTable() {
  import('./resources.js?v=token-usage-1')
    .then(({ renderResourcesTable }) => {
      if (typeof document === 'undefined') return;
      renderResourcesTable();
    })
    .catch(() => {});
}

export function addTimetable() {
  state.timetables.push({
    id: uid(), name: 'New Schedule',
    beginDay: 'Monday', endDay: 'Friday',
    beginTime: '09:00', endTime: '17:00',
  });
  renderTimetablesTable();
  refreshResourcesTable();
}

export function removeTimetable(id) {
  if (state.timetables.length <= 1) return;
  state.timetables = state.timetables.filter(t => t.id !== id);
  state.resources.forEach(r => { if (r.timetableId === id) r.timetableId = state.timetables[0].id; });
  renderTimetablesTable();
  refreshResourcesTable();
}

export function saveTimetable(id, field, value) {
  const t = state.timetables.find(t => t.id === id);
  if (t) t[field] = value;
}

function splitHm(value) {
  const parts = String(value || '00:00').split(':');
  const h = HOURS_24.includes(parts[0]) ? parts[0] : '00';
  const m = MINUTES_60.includes(parts[1]) ? parts[1] : '00';
  return { h, m };
}

export function saveTimetablePart(id, field, part, value) {
  const t = state.timetables.find(t => t.id === id);
  if (!t) return;
  const hm = splitHm(t[field]);
  if (part === 'h') hm.h = HOURS_24.includes(value) ? value : hm.h;
  if (part === 'm') hm.m = MINUTES_60.includes(value) ? value : hm.m;
  t[field] = `${hm.h}:${hm.m}`;
}

export function renderTimetablesTable() {
  const tbody = document.getElementById('tt-tbody');
  if (!tbody) return;

  const dayOpts = sel => DAYS.map(d =>
    `<option${d === sel ? ' selected' : ''}>${d}</option>`
  ).join('');
  const hhOpts = sel => HOURS_24.map(h =>
    `<option value="${h}"${h === sel ? ' selected' : ''}>${h}</option>`
  ).join('');
  const mmOpts = sel => MINUTES_60.map(m =>
    `<option value="${m}"${m === sel ? ' selected' : ''}>${m}</option>`
  ).join('');

  tbody.innerHTML = state.timetables.map(t => {
    const b = splitHm(t.beginTime);
    const e = splitHm(t.endTime);
    return `
    <tr>
      <td><input type="text" value="${esc(t.name)}" style="width:150px"
          oninput="saveTimetable(${t.id},'name',this.value)"></td>
      <td><select onchange="saveTimetable(${t.id},'beginDay',this.value)">${dayOpts(t.beginDay)}</select></td>
      <td><select onchange="saveTimetable(${t.id},'endDay',this.value)">${dayOpts(t.endDay)}</select></td>
      <td>
        <div class="time-sel-wrap">
          <select onchange="saveTimetablePart(${t.id},'beginTime','h',this.value)">${hhOpts(b.h)}</select>
          <span>:</span>
          <select onchange="saveTimetablePart(${t.id},'beginTime','m',this.value)">${mmOpts(b.m)}</select>
        </div>
      </td>
      <td>
        <div class="time-sel-wrap">
          <select onchange="saveTimetablePart(${t.id},'endTime','h',this.value)">${hhOpts(e.h)}</select>
          <span>:</span>
          <select onchange="saveTimetablePart(${t.id},'endTime','m',this.value)">${mmOpts(e.m)}</select>
        </div>
      </td>
      <td><button class="tbl-btn-remove" onclick="removeTimetable(${t.id})"
          ${state.timetables.length === 1 ? 'disabled' : ''} title="Remove">✕</button></td>
    </tr>
  `; }).join('');
}

// Expose functions globally for onclick handlers
globalThis.addTimetable = addTimetable;
globalThis.removeTimetable = removeTimetable;
globalThis.saveTimetable = saveTimetable;
globalThis.saveTimetablePart = saveTimetablePart;
