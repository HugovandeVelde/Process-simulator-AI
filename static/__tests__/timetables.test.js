import { describe, it, expect, beforeEach } from 'vitest';
import { state, uid } from '../state.js';
import { addTimetable, removeTimetable, saveTimetable, saveTimetablePart, renderTimetablesTable } from '../timetables.js';

beforeEach(() => {
  state._nextId = 1;
  state.timetables = [];
  state.resources = [];

  // Provide DOM elements
  document.body.innerHTML = '<table><tbody id="tt-tbody"></tbody></table>';
});

describe('addTimetable', () => {
  it('adds a timetable with default values', () => {
    addTimetable();
    expect(state.timetables).toHaveLength(1);
    expect(state.timetables[0].name).toBe('New Schedule');
    expect(state.timetables[0].beginDay).toBe('Monday');
    expect(state.timetables[0].endDay).toBe('Friday');
    expect(state.timetables[0].beginTime).toBe('09:00');
    expect(state.timetables[0].endTime).toBe('17:00');
  });

  it('assigns unique IDs', () => {
    addTimetable();
    addTimetable();
    expect(state.timetables[0].id).not.toBe(state.timetables[1].id);
  });
});

describe('removeTimetable', () => {
  it('does not remove the last timetable', () => {
    addTimetable();
    const id = state.timetables[0].id;
    removeTimetable(id);
    expect(state.timetables).toHaveLength(1);
  });

  it('removes a timetable when multiple exist', () => {
    addTimetable();
    addTimetable();
    const id = state.timetables[1].id;
    removeTimetable(id);
    expect(state.timetables).toHaveLength(1);
  });

  it('reassigns resources to first timetable when their timetable is removed', () => {
    addTimetable();
    addTimetable();
    const firstId = state.timetables[0].id;
    const secondId = state.timetables[1].id;
    state.resources = [{ id: 100, name: 'R', timetableId: secondId }];
    removeTimetable(secondId);
    expect(state.resources[0].timetableId).toBe(firstId);
  });
});

describe('saveTimetable', () => {
  it('updates a field on the timetable', () => {
    addTimetable();
    const id = state.timetables[0].id;
    saveTimetable(id, 'name', 'Office Hours');
    expect(state.timetables[0].name).toBe('Office Hours');
  });

  it('does nothing for unknown id', () => {
    addTimetable();
    saveTimetable(999, 'name', 'Nope');
    expect(state.timetables[0].name).toBe('New Schedule');
  });
});

describe('saveTimetablePart', () => {
  it('updates hour part of beginTime', () => {
    addTimetable();
    const id = state.timetables[0].id;
    saveTimetablePart(id, 'beginTime', 'h', '10');
    expect(state.timetables[0].beginTime).toBe('10:00');
  });

  it('updates minute part of endTime', () => {
    addTimetable();
    const id = state.timetables[0].id;
    saveTimetablePart(id, 'endTime', 'm', '30');
    expect(state.timetables[0].endTime).toBe('17:30');
  });

  it('ignores invalid hour values', () => {
    addTimetable();
    const id = state.timetables[0].id;
    saveTimetablePart(id, 'beginTime', 'h', '99');
    expect(state.timetables[0].beginTime).toBe('09:00');
  });

  it('does nothing for unknown id', () => {
    addTimetable();
    saveTimetablePart(999, 'beginTime', 'h', '10');
    expect(state.timetables[0].beginTime).toBe('09:00');
  });
});

describe('renderTimetablesTable', () => {
  it('renders rows for each timetable', () => {
    addTimetable();
    addTimetable();
    renderTimetablesTable();
    const rows = document.getElementById('tt-tbody').querySelectorAll('tr');
    expect(rows).toHaveLength(2);
  });

  it('does nothing when tbody is missing', () => {
    document.body.innerHTML = '';
    expect(() => renderTimetablesTable()).not.toThrow();
  });
});
