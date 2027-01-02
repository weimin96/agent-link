import {expect, it} from 'vitest';
import * as fc from 'fast-check';
import {propertyCheck} from '../../test-utils/propertyCheck';
import {disconnectedFacts} from './desktopFacts';
import {SnapshotOrder} from './snapshotOrder';
import {createSnapshotStore} from './snapshotStore';

type Completion = {id: number; scope: number; failed: boolean};
type Read = Completion & {settle: () => void; result: Promise<unknown>};
const actions = fc.array(fc.oneof(
  fc.record({kind: fc.constant('issue' as const), failed: fc.boolean()}),
  fc.record({kind: fc.constant('complete' as const), slot: fc.nat(20)}),
  fc.record({kind: fc.constant('retire' as const), mechanism: fc.constantFrom('write', 'switch', 'revoke')}),
), {minLength: 4, maxLength: 64});

it('property: ordered observations keep the newest confirmed snapshot and error across retirements', async () => {
  await fc.assert(fc.asyncProperty(actions, async (steps) => {
    const order = new SnapshotOrder();
    const store = createSnapshotStore(disconnectedFacts);
    const pending: Read[] = [];
    const history: Completion[] = [];
    let authority = 0, renderScope = {};
    let report: unknown = null;
    let issued = 0;

    // A mutation/view replacement is already authoritatively reflected in the
    // UI. The older native reads must never restore its previous state.
    const marker = () => `authority-${authority}`;
    store.patch({localDeviceName: marker()});

    const check = () => {
      // Declarative history oracle: choose the latest issued *completed*
      // success in this authority, independently of the latest outcome.
      const relevant = history.filter(r => r.scope === authority).sort((a,b) => b.id-a.id);
      const confirmed = relevant.find(r => !r.failed);
      expect(store.getSnapshot().localDeviceName).toBe(confirmed ? `read-${confirmed.id}` : marker());
      const newest = relevant[0];
      expect(report).toBe(newest?.failed ? newest.id : null);
      expect(store.getSnapshot().auditEvents).toBe(disconnectedFacts.auditEvents);
    };
    const complete = async (slot: number) => {
      if (!pending.length) return;
      const [read] = pending.splice(slot % pending.length, 1);
      if (!read) throw new Error('missing scheduled read');
      history.push(read);
      read.settle();
      const outcome = await read.result;
      if (read.scope !== authority) expect(outcome).toBeNull();
      check();
    };
    for (const step of steps) {
      if (step.kind === 'issue') {
        const id = ++issued, scope = authority, selected = renderScope;
        let resolve!: (value: string) => void, reject!: (reason: number) => void;
        const nativeResult = new Promise<string>((ok,fail) => {resolve=ok; reject=fail;});
        const result = order.read(() => nativeResult, () => selected === renderScope,
          value => store.patch({localDeviceName: value}), error => { report=error; }).catch(error => error);
        pending.push({id, scope, failed: step.failed, result, settle: () => {
          if (step.failed) reject(id);
          else resolve(`read-${id}`);
        }});
      } else if (step.kind === 'complete') {
        await complete(step.slot);
      } else {
        ++authority;
        if (step.mechanism === 'switch') renderScope = {};
        else order.retire();
        store.patch({localDeviceName: marker()});
        report = null;
      }
      check();
    }
    // Old work must remain unable to publish even if it finishes last.
    while (pending.length) await complete(pending.length-1);
  }), propertyCheck(180));
});
