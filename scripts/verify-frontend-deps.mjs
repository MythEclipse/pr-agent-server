// Regression guard for the production dependency bump (PR #55).
//
// Locks the two evidenced issues in place:
//   1. `tailwindcss` and `@tailwindcss/vite` must stay version-aligned in
//      package.json — a stale `tailwindcss` range (^4.3.3) drifted behind the
//      Vite plugin (^4.3.5) and almost shipped.
//   2. The major `typescript` bump (^5.9.3 → ^7.1.2) must actually be honored:
//      package.json range and installed version must agree, and `tsc` must
//      remain clean under the installed major (verified by `npm run types:check`,
//      but this keeps the manifest honest between installs).
//
// Run with: node scripts/verify-frontend-deps.mjs
import { readFileSync } from 'node:fs';
import assert from 'node:assert';

const selfDir = new URL('./', import.meta.url); // directory this script lives in
const root = new URL('../', selfDir); // repository root
const pkg = JSON.parse(readFileSync(new URL('package.json', root), 'utf8'));

export function rangeVersion(range) {
    // Strip prefixes/whitespace, take the leading X.Y.Z.
    const m = String(range).match(/^[\s~^>=<]*(\d+)\.(\d+)\.(\d+)/);
    assert(m, `unparseable version range: ${range}`);
    return [Number(m[1]), Number(m[2]), Number(m[3])];
}

export function satisfies(version, range) {
    const [rv, rm, rp] = rangeVersion(range);
    const [v, m, p] = rangeVersion(version); // installed versions are exact X.Y.Z
    if (v !== rv) return false;
    // A version satisfies a `^` range when its minor line is above the range's,
    // or on the same minor line with a patch at least the range's patch
    // (e.g. 7.2.0 satisfies ^7.1.2; 7.1.1 does not).
    return m > rm || (m === rm && p >= rp);
}

if (import.meta.url === `file://${process.argv[1]}`) {
    // 1. tailwindcss core and its Vite plugin must share a minor line.
    const coreRange = pkg.dependencies.tailwindcss;
    const pluginRange = pkg.dependencies['@tailwindcss/vite'];
    assert(coreRange && pluginRange, 'missing tailwindcss dependency entries');
    const [coreMajor, coreMinor, corePatch] = rangeVersion(coreRange);
    const [pluginMajor, pluginMinor, pluginPatch] = rangeVersion(pluginRange);
    assert.deepStrictEqual(
        [coreMajor, coreMinor, corePatch],
        [pluginMajor, pluginMinor, pluginPatch],
        'tailwindcss version drift vs @tailwindcss/vite (core and plugin must stay aligned)',
    );

    // 2. typescript major bump: manifest range and installed copy agree.
    const tsRange = pkg.dependencies.typescript;
    const installedTs = JSON.parse(readFileSync(new URL('node_modules/typescript/package.json', root), 'utf8')).version;
    assert.ok(satisfies(installedTs, tsRange), `installed typescript ${installedTs} outside ${tsRange}`);
    const installedCore = JSON.parse(
        readFileSync(new URL('node_modules/tailwindcss/package.json', root), 'utf8'),
    ).version;
    assert.ok(satisfies(installedCore, coreRange), `installed tailwindcss ${installedCore} outside ${coreRange}`);

    console.log(
        `ok: tailwindcss ${installedCore} & @tailwindcss/vite ${pluginRange} aligned; typescript ${installedTs} satisfies ${tsRange}`,
    );
}
