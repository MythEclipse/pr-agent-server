// Regression tests for scripts/verify-frontend-deps.mjs.
//
// Covers the PR #55 review finding: `satisfies` wrongly rejected a higher
// minor on the same major (e.g. 7.2.0 against ^7.1.2) because it still
// required p >= rp.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { rangeVersion, satisfies } from './verify-frontend-deps.mjs';

test('rangeVersion parses the leading X.Y.Z from a range', () => {
    assert.deepStrictEqual(rangeVersion('^7.1.2'), [7, 1, 2]);
    assert.deepStrictEqual(rangeVersion('^4.3.5'), [4, 3, 5]);
    assert.deepStrictEqual(rangeVersion('  >=7.1.2'), [7, 1, 2]);
});

test('satisfies accepts an equal version', () => {
    assert.ok(satisfies('7.1.2', '^7.1.2'));
    assert.ok(satisfies('4.3.5', '^4.3.5'));
});

test('satisfies accepts a higher minor on the same major (PR #55 regression case)', () => {
    assert.ok(satisfies('7.2.0', '^7.1.2'), '7.2.0 must satisfy ^7.1.2');
    assert.ok(satisfies('7.3.0', '^7.1.2'), '7.3.0 must satisfy ^7.1.2');
    assert.ok(satisfies('4.4.0', '^4.3.5'), '4.4.0 must satisfy ^4.3.5');
});

test('satisfies rejects a lower patch on the same minor', () => {
    assert.strictEqual(satisfies('7.1.1', '^7.1.2'), false, '7.1.1 must not satisfy ^7.1.2');
    assert.strictEqual(satisfies('4.3.4', '^4.3.5'), false, '4.3.4 must not satisfy ^4.3.5');
});

test('satisfies rejects a different major', () => {
    assert.strictEqual(satisfies('8.0.0', '^7.1.2'), false, '8.0.0 must not satisfy ^7.1.2');
    assert.strictEqual(satisfies('6.9.9', '^7.1.2'), false, '6.9.9 must not satisfy ^7.1.2');
});
