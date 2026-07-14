import { describe, it, expect, beforeEach, vi } from 'vitest';
import { state } from '../state.js';
import { cardIdFor } from '../utils.js';
import {
    gatewayFieldKey,
    attachGatewayHandlers,
    redistributeBranchProbabilities,
    synthesizeDefaultGatewaysFromGraph,
    renderGatewayCardElement,
    addGatewayDep,
    removeGatewayBranchDep,
    removeGatewayTaskDep,
    deleteGateway,
} from '../gateways.js';

// ─── shared gateway fixtures ─────────────────────────

const GW_EXCLUSIVE = {
    gateway_id: 'GW1',
    gateway_name: 'Review',
    kind: 'exclusive',
    branches: [
        { branch_id: 'e_yes', branch_label: 'Yes', probability: 0.4 },
        { branch_id: 'e_maybe', branch_label: 'Maybe', probability: 0.3 },
        { branch_id: 'e_no', branch_label: 'No', probability: 0.3 },
    ],
    max_iterations: 10,
};

const GW_ZEROS = {
    gateway_id: 'GW_zeros',
    gateway_name: 'Zero Split',
    kind: 'exclusive',
    branches: [
        { branch_id: 'e1', branch_label: 'A', probability: 0.5 },
        { branch_id: 'e2', branch_label: 'B', probability: 0.0 },
        { branch_id: 'e3', branch_label: 'C', probability: 0.0 },
    ],
    max_iterations: 5,
};

// Helper: render a list of gateway objects into a container element.
function renderGatewaysInto(gateways, container) {
    container.innerHTML = '';
    gateways.forEach((gw, idx) => {
        const el = renderGatewayCardElement(gw, idx);
        if (el) container.appendChild(el);
    });
}

// ─── renderGatewayCardElement card rendering ──────────

describe('renderGatewayCardElement card rendering', () => {
    let container;

    beforeEach(() => {
        document.body.innerHTML = '';
        container = document.createElement('div');
        document.body.appendChild(container);
        state.aiChosenKeys.clear();
        state.userOverriddenKeys.clear();
        state.aiValues = {};
    });

    it('renders one card per gateway with branch rows', () => {
        const gw = {
            gateway_id: 'GW1',
            gateway_name: 'Review',
            kind: 'exclusive',
            branches: [
                { branch_id: 'e_yes', branch_label: 'Yes', probability: 0.7 },
                { branch_id: 'e_no', branch_label: 'No', probability: 0.3 },
            ],
            max_iterations: 10,
        };
        container.appendChild(renderGatewayCardElement(gw, 0));

        // Gateway cards reuse the `.task-card` class for visual consistency;
        // the `data-gateway-id` attribute distinguishes them from task cards.
        const card = container.querySelector('.task-card[data-gateway-id]');
        expect(card).not.toBeNull();
        expect(card.dataset.gatewayId).toBe('GW1');
        const rows = card.querySelectorAll('tbody tr');
        expect(rows.length).toBe(2);
        expect(rows[0].dataset.branchId).toBe('e_yes');
        // Probability inputs render as percentages (0.7 → "70.0", 0.3 → "30.0").
        const yesInput = card.querySelector('input.gw-prob[data-branch-id="e_yes"]');
        expect(parseFloat(yesInput.value)).toBeCloseTo(70, 1);
        // Header has indexed badge + collapse button (mirrors task-card layout).
        expect(card.querySelector('.task-card-hd')).not.toBeNull();
        expect(card.querySelector('.task-collapse-btn')).not.toBeNull();
    });

    it('omits max-iterations row for parallel gateways', () => {
        const gw = {
            gateway_id: 'GW2',
            gateway_name: 'Split',
            kind: 'parallel',
            branches: [],
        };
        container.appendChild(renderGatewayCardElement(gw, 0));

        expect(container.querySelector('.gw-max-iter')).toBeNull();
    });

    it('does not apply ai-class when branch probability is uniform (1/n)', () => {
        const key = 'gateway:GW1:branch:e_yes';
        state.aiChosenKeys.add(key);
        const gw = {
            gateway_id: 'GW1', gateway_name: 'Review', kind: 'exclusive',
            branches: [
                { branch_id: 'e_yes', branch_label: 'Yes', probability: 0.5 },
                { branch_id: 'e_no',  branch_label: 'No',  probability: 0.5 },
            ],
            max_iterations: 10,
        };
        container.appendChild(renderGatewayCardElement(gw, 0));
        const probInput = container.querySelector('input.gw-prob[data-branch-id="e_yes"]');
        expect(probInput).not.toBeNull();
        expect(probInput.className).not.toContain('ai-chosen');
    });

    it('applies ai-class when branch probability is non-uniform AND key is in aiChosenKeys', () => {
        const key = 'gateway:GW1:branch:e_yes';
        state.aiChosenKeys.add(key);
        const gw = {
            gateway_id: 'GW1', gateway_name: 'Review', kind: 'exclusive',
            branches: [
                { branch_id: 'e_yes', branch_label: 'Yes', probability: 0.8 },
                { branch_id: 'e_no',  branch_label: 'No',  probability: 0.2 },
            ],
            max_iterations: 10,
        };
        container.appendChild(renderGatewayCardElement(gw, 0));
        const probInput = container.querySelector('input.gw-prob[data-branch-id="e_yes"]');
        expect(probInput.className).toContain('ai-chosen');
    });
});

// ─── attachGatewayHandlers ───────────────────────────

describe('attachGatewayHandlers', () => {
    let container;

    beforeEach(() => {
        document.body.innerHTML = '';
        container = document.createElement('div');
        document.body.appendChild(container);
        state.aiChosenKeys.clear();
        state.userOverriddenKeys.clear();
        state.aiValues = {};

        // Seed state so handler helpers can find the gateway
        state.lastParameterSet = {
            gateways: [structuredClone(GW_EXCLUSIVE)],
        };

        renderGatewaysInto(state.lastParameterSet.gateways, container);
        attachGatewayHandlers();
    });

    it('rejects NaN input on probability change and reverts the value', () => {
        const probInput = container.querySelector('.gw-prob');
        expect(probInput).not.toBeNull();

        // Record the original state probability (decimal 0–1)
        const originalProb = state.lastParameterSet.gateways[0].branches[0].probability;

        // Simulate user typing a non-numeric value
        probInput.value = 'abc';
        probInput.dispatchEvent(new Event('change', { bubbles: true }));

        // Input shows percentages now (e.g. 0.4 → "40.0"); revert restores percent string.
        expect(parseFloat(probInput.value)).toBeCloseTo(originalProb * 100, 3);

        // State (still in decimal 0–1) should be unchanged
        expect(state.lastParameterSet.gateways[0].branches[0].probability).toBeCloseTo(originalProb, 5);
    });

    it('rejects max-iter < 1 and reverts the value', () => {
        const maxIterInput = container.querySelector('.gw-max-iter');
        expect(maxIterInput).not.toBeNull();

        const originalIter = state.lastParameterSet.gateways[0].max_iterations;

        // Simulate user entering -3
        maxIterInput.value = '-3';
        maxIterInput.dispatchEvent(new Event('change', { bubbles: true }));

        // Input should revert to original max_iterations
        expect(parseInt(maxIterInput.value, 10)).toBe(originalIter);

        // State should be unchanged
        expect(state.lastParameterSet.gateways[0].max_iterations).toBe(originalIter);
    });
});

// ─── redistributeBranchProbabilities ─────────────────

describe('redistributeBranchProbabilities', () => {
    beforeEach(() => {
        state.lastParameterSet = {
            gateways: [
                structuredClone(GW_EXCLUSIVE),
                structuredClone(GW_ZEROS),
            ],
        };
        state.aiChosenKeys.clear();
        state.userOverriddenKeys.clear();
        state.aiValues = {};
    });

    it('proportionally redistributes remainder to siblings', () => {
        // GW1: e_yes=0.4, e_maybe=0.3, e_no=0.3
        // Edit e_yes → 0.6; siblings {e_maybe=0.3, e_no=0.3} total 0.6
        // scale = (1 - 0.6) / 0.6 = 0.4/0.6 ≈ 0.667
        // e_maybe → 0.3 * 0.667 ≈ 0.2, e_no → 0.3 * 0.667 ≈ 0.2
        const out = redistributeBranchProbabilities('GW1', 'e_yes', 0.6);
        const edited = out.find(b => b.branch_id === 'e_yes');
        const maybe = out.find(b => b.branch_id === 'e_maybe');
        const no = out.find(b => b.branch_id === 'e_no');
        expect(edited.probability).toBeCloseTo(0.6, 5);
        expect(maybe.probability).toBeCloseTo(0.2, 5);
        expect(no.probability).toBeCloseTo(0.2, 5);
    });

    it('clamps over-1 input to 1 and zeros all siblings', () => {
        // GW1: e_yes → 1.5, clamped to 1.0; remainder = 0; siblings → 0.0
        const out = redistributeBranchProbabilities('GW1', 'e_yes', 1.5);
        const edited = out.find(b => b.branch_id === 'e_yes');
        const maybe = out.find(b => b.branch_id === 'e_maybe');
        const no = out.find(b => b.branch_id === 'e_no');
        expect(edited.probability).toBeCloseTo(1.0, 5);
        expect(maybe.probability).toBeCloseTo(0.0, 5);
        expect(no.probability).toBeCloseTo(0.0, 5);
    });

    it('clamps below-0 input to 0 and proportionally redistributes remainder', () => {
        // GW1: e_yes → -0.2, clamped to 0.0; remainder = 1.0
        // siblings {e_maybe=0.3, e_no=0.3} total 0.6; scale = 1.0/0.6 ≈ 1.667
        // e_maybe → 0.3 * 1.667 ≈ 0.5, e_no → 0.5
        const out = redistributeBranchProbabilities('GW1', 'e_yes', -0.2);
        const edited = out.find(b => b.branch_id === 'e_yes');
        const maybe = out.find(b => b.branch_id === 'e_maybe');
        const no = out.find(b => b.branch_id === 'e_no');
        expect(edited.probability).toBeCloseTo(0.0, 5);
        expect(maybe.probability).toBeCloseTo(0.5, 5);
        expect(no.probability).toBeCloseTo(0.5, 5);
    });

    it('all-zero siblings get even split when edited leaves remainder', () => {
        // GW_zeros: e1=0.5, e2=0.0, e3=0.0
        // Edit e1 → 0.5; siblings {e2=0, e3=0} total 0; even split of 0.5
        // e2 → 0.25, e3 → 0.25
        const out = redistributeBranchProbabilities('GW_zeros', 'e1', 0.5);
        const e2 = out.find(b => b.branch_id === 'e2');
        const e3 = out.find(b => b.branch_id === 'e3');
        expect(e2.probability).toBeCloseTo(0.25, 5);
        expect(e3.probability).toBeCloseTo(0.25, 5);
    });
});

// ─── attachGatewayHandlers: max-iter = 0 ─────────────

describe('attachGatewayHandlers max-iter zero rejection', () => {
    let container;

    beforeEach(() => {
        document.body.innerHTML = '';
        container = document.createElement('div');
        document.body.appendChild(container);
        state.aiChosenKeys.clear();
        state.userOverriddenKeys.clear();
        state.aiValues = {};

        state.lastParameterSet = {
            gateways: [structuredClone(GW_EXCLUSIVE)],
        };

        renderGatewaysInto(state.lastParameterSet.gateways, container);
        attachGatewayHandlers();
    });

    it('rejects max-iter = 0 and reverts to prior state value', () => {
        const maxIterInput = container.querySelector('.gw-max-iter');
        expect(maxIterInput).not.toBeNull();

        const originalIter = state.lastParameterSet.gateways[0].max_iterations;

        maxIterInput.value = '0';
        maxIterInput.dispatchEvent(new Event('change', { bubbles: true }));

        expect(parseInt(maxIterInput.value, 10)).toBe(originalIter);
        expect(state.lastParameterSet.gateways[0].max_iterations).toBe(originalIter);
    });
});

// ─── gatewayFieldKey ─────────────────────────────────

describe('gatewayFieldKey', () => {
    it('builds branch probability keys', () => {
        expect(gatewayFieldKey('GW1', 'e_yes', 'branch_probability'))
            .toBe('gateway:GW1:branch:e_yes');
    });

    it('builds max_iterations keys', () => {
        expect(gatewayFieldKey('GW1', null, 'max_iterations'))
            .toBe('gateway:GW1:max_iterations');
    });

    it('builds generic keys for unknown field types', () => {
        expect(gatewayFieldKey('GW1', null, 'some_field'))
            .toBe('gateway:GW1:some_field');
    });
});

describe('synthesizeDefaultGatewaysFromGraph', () => {
    it('returns empty array when graph is null or has no gateway nodes', () => {
        expect(synthesizeDefaultGatewaysFromGraph(null)).toEqual([]);
        expect(synthesizeDefaultGatewaysFromGraph({ nodes: [], edges: [] })).toEqual([]);
        expect(synthesizeDefaultGatewaysFromGraph({
            nodes: [{ id: 'T', name: 'task', kind: 'task' }],
            edges: [],
        })).toEqual([]);
    });

    it('synthesizes uniform 1/n probabilities for an exclusive gateway', () => {
        const graph = {
            nodes: [
                { id: 'GW1', name: 'review', kind: 'exclusive_gateway' },
                { id: 'A', name: '', kind: 'task' },
                { id: 'B', name: '', kind: 'task' },
            ],
            edges: [
                { id: 'e_yes', source_id: 'GW1', target_id: 'A', name: 'Yes' },
                { id: 'e_no',  source_id: 'GW1', target_id: 'B', name: 'No' },
            ],
        };
        const result = synthesizeDefaultGatewaysFromGraph(graph);
        expect(result.length).toBe(1);
        expect(result[0].gateway_id).toBe('GW1');
        expect(result[0].kind).toBe('exclusive');
        expect(result[0].max_iterations).toBe(10);
        expect(result[0].branches.length).toBe(2);
        expect(result[0].branches[0].probability).toBeCloseTo(0.5, 5);
        expect(result[0].branches[1].probability).toBeCloseTo(0.5, 5);
        expect(result[0].branches[0].branch_label).toBe('Yes');
    });

    it('synthesizes empty branches for parallel gateway', () => {
        const graph = {
            nodes: [
                { id: 'PG', name: 'split', kind: 'parallel_gateway' },
                { id: 'A', name: '', kind: 'task' },
                { id: 'B', name: '', kind: 'task' },
            ],
            edges: [
                { id: 'e1', source_id: 'PG', target_id: 'A' },
                { id: 'e2', source_id: 'PG', target_id: 'B' },
            ],
        };
        const result = synthesizeDefaultGatewaysFromGraph(graph);
        expect(result.length).toBe(1);
        expect(result[0].kind).toBe('parallel');
        expect(result[0].branches).toEqual([]);
        expect(result[0].max_iterations).toBeNull();
    });

    it('skips unsupported nodes whose name/id does not look like a gateway', () => {
        // Defense-in-depth: even if a future BPMN element type slips through
        // as Unsupported, the synthesizer must not render it as a gateway
        // unless its identity reads like one. Pins the laneSet false-positive fix.
        const graph = {
            nodes: [
                { id: 'LaneSet_1', name: '', kind: 'unsupported' },
                { id: 'EBG_1', name: 'eventBasedGateway', kind: 'unsupported' },
            ],
            edges: [
                { id: 'e1', source_id: 'EBG_1', target_id: 'X' },
            ],
        };
        const result = synthesizeDefaultGatewaysFromGraph(graph);
        // LaneSet_1 dropped (no "gateway" in name or id);
        // EBG_1 kept (name contains "gateway").
        expect(result.length).toBe(1);
        expect(result[0].gateway_id).toBe('EBG_1');
    });
});

// ─── toggleGatewayCollapse ────────────────────────────

describe('toggleGatewayCollapse', () => {
    let container;

    beforeEach(async () => {
        document.body.innerHTML = '';
        container = document.createElement('div');
        document.body.appendChild(container);
        state.aiChosenKeys.clear();
        state.userOverriddenKeys.clear();
        state.aiValues = {};
        state.gatewayUiState = {};
        state.lastParameterSet = {
            gateways: [structuredClone(GW_EXCLUSIVE)],
        };
        renderGatewaysInto(state.lastParameterSet.gateways, container);
    });

    it('flips the .collapsed class on the rendered card', async () => {
        const { toggleGatewayCollapse } = await import('../gateways.js');
        const cardBefore = container.querySelector('.task-card[data-gateway-id="GW1"]');
        expect(cardBefore.classList.contains('collapsed')).toBe(false);

        toggleGatewayCollapse('GW1');

        const cardAfter = container.querySelector('.task-card[data-gateway-id="GW1"]');
        expect(cardAfter).not.toBeNull();
        expect(cardAfter.classList.contains('collapsed')).toBe(true);
        expect(state.gatewayUiState['GW1'].collapsed).toBe(true);

        // Toggle back
        toggleGatewayCollapse('GW1');
        const cardFinal = container.querySelector('.task-card[data-gateway-id="GW1"]');
        expect(cardFinal.classList.contains('collapsed')).toBe(false);
    });
});

describe('gateway card rendering', () => {
    it('gateway cards carry data-card-id="gateway:<id>"', () => {
        const gw = { gateway_id: 'gw_review', gateway_name: 'Contract review',
                     kind: 'exclusive', branches: [], max_iterations: 10 };
        const el = renderGatewayCardElement(gw, 0);
        expect(el).toBeTruthy();
        expect(el.dataset.cardId).toBe(cardIdFor('gateway', 'gw_review'));
    });
});

describe('renderGatewayCardElement', () => {
    it('returns a single DOM Element', () => {
        const gw = { gateway_id: 'gw_review', gateway_name: 'Review',
                     kind: 'exclusive', branches: [], max_iterations: 10 };
        const el = renderGatewayCardElement(gw, 0);
        expect(el).toBeInstanceOf(HTMLElement);
        expect(el.dataset.cardId).toBe('gateway:gw_review');
    });
});

// ─── gateway runs-after UI ───────────────────────────

describe('gateway runs-after section', () => {
    beforeEach(() => {
        document.body.innerHTML = '';
        state.aiChosenKeys.clear();
        state.userOverriddenKeys.clear();
        state.aiValues = {};
    });

    function gwWithDeps(branchDeps = [], taskDeps = []) {
        return {
            gateway_id: 'GW2',
            gateway_name: 'GW2',
            kind: 'exclusive',
            branches: [{ branch_id: 'g2_yes', branch_label: 'Yes', probability: 1.0 }],
            max_iterations: 10,
            branch_dependencies: branchDeps,
            task_dependencies: taskDeps,
        };
    }

    it('renders a Runs after section with no-deps message when both lists empty', () => {
        state.lastParameterSet = { gateways: [gwWithDeps()], tasks: [] };
        const el = renderGatewayCardElement(gwWithDeps(), 0);
        const wrap = el.querySelector('.task-deps-wrap');
        expect(wrap).toBeTruthy();
        expect(wrap.querySelector('.dep-lbl').textContent).toBe('Runs after:');
        expect(wrap.querySelector('.dep-none')).toBeTruthy();
    });

    it('renders a branch-dep pill with the diamond glyph', () => {
        const otherGw = {
            gateway_id: 'G1',
            gateway_name: 'G1',
            kind: 'exclusive',
            branches: [{ branch_id: 'g1_yes', branch_label: 'Yes', probability: 1.0 }],
            max_iterations: 10,
        };
        const gw = gwWithDeps([{ gateway_id: 'G1', branch_id: 'g1_yes' }], []);
        state.lastParameterSet = { gateways: [otherGw, gw], tasks: [] };
        const el = renderGatewayCardElement(gw, 0);
        const pill = el.querySelector('.dep-pill-branch');
        expect(pill).toBeTruthy();
        expect(pill.textContent).toContain('◆');
        expect(pill.textContent).toContain('Yes'); // branch label
    });

    it('renders a task-dep pill (no diamond, plain dep-pill class)', () => {
        const gw = gwWithDeps([], ['SomeTask']);
        state.lastParameterSet = { gateways: [gw] };
        state.model = { tasks: [{ name: 'SomeTask' }] };
        const el = renderGatewayCardElement(gw, 0);
        const pills = el.querySelectorAll('.dep-pill');
        // One plain pill, no .dep-pill-branch.
        expect(pills.length).toBe(1);
        expect(pills[0].classList.contains('dep-pill-branch')).toBe(false);
        expect(pills[0].textContent).toContain('SomeTask');
    });

    it('dropdown excludes the current gateway from gateway-branch options', () => {
        const otherGw = {
            gateway_id: 'G1',
            gateway_name: 'G1',
            kind: 'exclusive',
            branches: [{ branch_id: 'g1_yes', branch_label: 'Yes', probability: 1.0 }],
            max_iterations: 10,
        };
        const self = gwWithDeps();
        state.lastParameterSet = { gateways: [otherGw, self], tasks: [] };
        const el = renderGatewayCardElement(self, 0);
        const select = el.querySelector('.dep-add-select');
        expect(select).toBeTruthy();
        const optionValues = Array.from(select.querySelectorAll('option')).map(o => o.value);
        // G1 branch is offered; GW2 (self) branch is NOT.
        expect(optionValues.some(v => v.startsWith('branch:G1|'))).toBe(true);
        expect(optionValues.some(v => v.startsWith('branch:GW2|'))).toBe(false);
    });
});


describe('gateway mutation edge cases', () => {
    beforeEach(() => {
        document.body.innerHTML = '<div id="process-objects-section"></div>';
        state.model = { tasks: [{ name: 'Task 1' }, { name: 'Task 2' }], graph: { nodes: [], edges: [] } };
        state.taskCfg = {};
        state.gatewayUiState = {};
        state.aiChosenKeys.clear();
        state.userOverriddenKeys.clear();
        state.aiValues = {};
        state.lastParameterSet = {
            gateways: [
                {
                    gateway_id: 'G1',
                    gateway_name: 'Gateway <One>',
                    kind: 'exclusive',
                    branches: [{ branch_id: 'yes', branch_label: '', probability: Number.NaN }],
                    max_iterations: null,
                },
                {
                    gateway_id: 'G2',
                    gateway_name: '',
                    kind: 'exclusive',
                    branches: [{ branch_id: 'go', branch_label: 'Go', probability: 1 }],
                    max_iterations: 2,
                    branch_dependencies: [],
                    task_dependencies: [],
                },
            ],
        };
    });

    it('renders fallback labels, escaped text, NaN percentages, and default max iterations', () => {
        const el = renderGatewayCardElement(state.lastParameterSet.gateways[0], 0);
        const quoted = renderGatewayCardElement({
            gateway_id: "G'\"&<>",
            gateway_name: "Quoted",
            kind: 'exclusive',
            branches: [{ branch_id: "b'\"&<>", probability: 1 }],
            max_iterations: 1,
        }, 0);

        expect(el.innerHTML).toContain('Gateway &lt;One&gt;');
        expect(quoted.outerHTML).toContain('&quot;');
        expect(quoted.outerHTML).toContain('&amp;');
        expect(el.textContent).toContain('yes');
        expect(el.querySelector('.gw-prob').value).toBe('0.0');
        expect(el.querySelector('.gw-max-iter').value).toBe('10');
        expect(el.querySelector('.task-summary').textContent).toContain('max iter 10');
    });

    it('rerenders a card after valid probability and max-iteration edits', () => {
        const container = document.getElementById('process-objects-section');
        container.appendChild(renderGatewayCardElement(structuredClone(GW_EXCLUSIVE), 0));
        state.lastParameterSet = { gateways: [structuredClone(GW_EXCLUSIVE)] };
        attachGatewayHandlers(container);

        const probInput = container.querySelector('.gw-prob[data-branch-id="e_yes"]');
        probInput.value = '60';
        probInput.dispatchEvent(new Event('change', { bubbles: true }));
        expect(state.lastParameterSet.gateways[0].branches.find(b => b.branch_id === 'e_yes').probability).toBeCloseTo(0.6);

        const maxIterInput = container.querySelector('.gw-max-iter');
        maxIterInput.value = '4';
        maxIterInput.dispatchEvent(new Event('change', { bubbles: true }));
        expect(state.lastParameterSet.gateways[0].max_iterations).toBe(4);
        expect(container.querySelector('.task-summary').textContent).toContain('max iter 4');
    });

    it('synthesizes gateways for object-shaped kinds without edge arrays', () => {
        const result = synthesizeDefaultGatewaysFromGraph({
            nodes: [
                { id: 'GX', kind: { kind: 'exclusive_gateway' } },
                { id: 'GP', kind: { kind: 'parallel_gateway' }, name: null },
                { id: 'Task', kind: { kind: 'task' } },
            ],
        });

        expect(result).toHaveLength(2);
        expect(result[0]).toMatchObject({ gateway_id: 'GX', gateway_name: '', kind: 'exclusive', branches: [], max_iterations: 10 });
        expect(result[1]).toMatchObject({ gateway_id: 'GP', gateway_name: '', kind: 'parallel', branches: [], max_iterations: null });
    });

    it('removes branch and task dependencies through attached handlers', () => {
        state.lastParameterSet.gateways[1].branch_dependencies = [{ gateway_id: 'G1', branch_id: 'yes' }];
        state.lastParameterSet.gateways[1].task_dependencies = ['Task 1'];
        const scope = document.createElement('div');
        scope.innerHTML = `
            <button class="gw-dep-remove" data-gateway-id="G2" data-dep-kind="branch" data-dep-idx="0"></button>
            <button class="gw-dep-remove" data-gateway-id="G2" data-dep-kind="task" data-dep-idx="0"></button>
        `;
        attachGatewayHandlers(scope);

        scope.querySelector('[data-dep-kind="branch"]').dispatchEvent(new Event('click'));
        scope.querySelector('[data-dep-kind="task"]').dispatchEvent(new Event('click'));

        expect(state.lastParameterSet.gateways[1].branch_dependencies).toEqual([]);
        expect(state.lastParameterSet.gateways[1].task_dependencies).toEqual([]);
    });

    it('ignores handler events with missing ids or invalid dependency indices', () => {
        const scope = document.createElement('div');
        scope.innerHTML = `
            <select class="gw-dep-add" data-gateway-id="G2"><option value=""></option></select>
            <button class="gw-dep-remove" data-gateway-id="G2" data-dep-kind="branch" data-dep-idx="bad"></button>
            <button class="gw-dep-remove" data-gateway-id="G2" data-dep-kind="unknown" data-dep-idx="0"></button>
            <button class="gw-collapse-btn"></button>
            <button class="gw-delete-btn"></button>
        `;
        attachGatewayHandlers(scope);

        expect(() => {
            scope.querySelector('.gw-dep-add').dispatchEvent(new Event('change'));
            scope.querySelectorAll('.gw-dep-remove').forEach(btn => btn.dispatchEvent(new Event('click')));
            scope.querySelector('.gw-collapse-btn').dispatchEvent(new Event('click'));
            scope.querySelector('.gw-delete-btn').dispatchEvent(new Event('click'));
        }).not.toThrow();
        expect(state.lastParameterSet.gateways).toHaveLength(2);
    });

    it('adds, deduplicates, and removes gateway dependencies while ignoring invalid values', () => {
        addGatewayDep('missing', 'task:Task 1');
        addGatewayDep('G2', '');
        addGatewayDep('G2', 'branch:G1');
        addGatewayDep('G2', 'branch:G2|go');
        addGatewayDep('G2', 'other:ignored');
        expect(state.lastParameterSet.gateways[1].branch_dependencies).toEqual([]);
        expect(state.lastParameterSet.gateways[1].task_dependencies).toEqual([]);

        delete state.lastParameterSet.gateways[1].branch_dependencies;
        delete state.lastParameterSet.gateways[1].task_dependencies;
        addGatewayDep('G2', 'branch:G1|yes');
        addGatewayDep('G2', 'branch:G1|yes');
        addGatewayDep('G2', 'task:Task 1');
        addGatewayDep('G2', 'task:Task 1');
        expect(state.lastParameterSet.gateways[1].branch_dependencies).toEqual([{ gateway_id: 'G1', branch_id: 'yes' }]);
        expect(state.lastParameterSet.gateways[1].task_dependencies).toEqual(['Task 1']);

        removeGatewayBranchDep('missing', 0);
        removeGatewayBranchDep('G2', -1);
        removeGatewayTaskDep('G2', 99);
        removeGatewayBranchDep('G2', 0);
        removeGatewayTaskDep('G2', 0);
        expect(state.lastParameterSet.gateways[1].branch_dependencies).toEqual([]);
        expect(state.lastParameterSet.gateways[1].task_dependencies).toEqual([]);
    });

    it('cleans task and gateway references when deleting a gateway', async () => {
        state.taskCfg = {
            a: { branchDeps: [{ gateway_id: 'G1', branch_id: 'yes' }, { gateway_id: 'Other', branch_id: 'x' }] },
            b: { branchDeps: null },
        };
        state.lastParameterSet.gateways[1].branch_dependencies = [{ gateway_id: 'G1', branch_id: 'yes' }];
        state.gatewayUiState.G1 = { collapsed: true };

        deleteGateway('missing');
        expect(state.lastParameterSet.gateways).toHaveLength(2);

        const originalConfirm = globalThis.confirm;
        globalThis.confirm = vi.fn(() => false);
        deleteGateway('G1');
        expect(state.lastParameterSet.gateways).toHaveLength(2);
        expect(globalThis.confirm.mock.calls[0][0]).toContain('reference');

        globalThis.confirm = vi.fn(() => true);
        deleteGateway('G1');
        await vi.dynamicImportSettled();

        expect(state.lastParameterSet.gateways.map(g => g.gateway_id)).toEqual(['G2']);
        expect(state.taskCfg.a.branchDeps).toEqual([{ gateway_id: 'Other', branch_id: 'x' }]);
        expect(state.lastParameterSet.gateways[0].branch_dependencies).toEqual([]);
        expect(state.gatewayUiState.G1).toBeUndefined();
        globalThis.confirm = originalConfirm;
    });
});

describe('gateway redistribution edge cases', () => {
    beforeEach(() => {
        state.lastParameterSet = {
            gateways: [
                { gateway_id: 'single', branches: [{ branch_id: 'only', probability: 0.2 }] },
                { gateway_id: 'nan', branches: [
                    { branch_id: 'a', probability: 0.4 },
                    { branch_id: 'b', probability: Number.NaN },
                    { branch_id: 'c', probability: 0 },
                ] },
            ],
        };
    });

    it('handles missing gateways, missing branches, single branches, and non-finite sibling totals', () => {
        expect(redistributeBranchProbabilities('missing', 'x', 0.5)).toEqual([]);
        expect(redistributeBranchProbabilities('single', 'missing', 0.5)).toEqual([{ branch_id: 'only', probability: 0.2 }]);
        expect(redistributeBranchProbabilities('single', 'only', 0.5)).toEqual([{ branch_id: 'only', probability: 1 }]);

        const redistributed = redistributeBranchProbabilities('nan', 'a', 0.25);
        expect(redistributed.find(b => b.branch_id === 'a').probability).toBe(0.25);
        expect(redistributed.find(b => b.branch_id === 'b').probability).toBeCloseTo(0.375);
        expect(redistributed.find(b => b.branch_id === 'c').probability).toBeCloseTo(0.375);
    });
});
