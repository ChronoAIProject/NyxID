#!/usr/bin/env node
// Exercise the Expo CLI's actual Zod consumers under the scoped override.
const assert = require('node:assert/strict');
const path = require('node:path');
const { createRequire } = require('node:module');
const expoRequire = createRequire(require.resolve('expo/package.json'));
const cli = expoRequire.resolve('@expo/cli/package.json');
const cliRequire = createRequire(cli);
const { z } = cliRequire('zod');
const { PluginSchema, DevToolsPluginOutputSchema } = require(path.join(path.dirname(cli), 'build/src/start/server/DevToolsPlugin.schema.js'));
const { createMCPDevToolsExtensionSchema } = require(path.join(path.dirname(cli), 'build/src/start/server/createMCPDevToolsExtensionSchema.js'));
const plugin = {
  packageName: 'compatibility-check', packageRoot: '/tmp/compatibility-check',
  cliExtensions: {description: 'Toolchain check', entryPoint: './entry.js', commands: [
    {name: 'inspect', title: 'Inspect', environments: ['cli', 'mcp'], parameters: [{name: 'count', type: 'number'}]},
  ]},
};
assert.ok(PluginSchema.safeParse(plugin).success);
const invalid = PluginSchema.safeParse({...plugin, packageName: ''});
assert.equal(invalid.success, false);
assert.ok(invalid.error.issues.length);
assert.ok(DevToolsPluginOutputSchema.safeParse([{type: 'text', text: 'ok', level: 'info'}]).success);
assert.equal(DevToolsPluginOutputSchema.safeParse([{type: 'image', url: 'invalid'}]).success, false);
const schema = createMCPDevToolsExtensionSchema(plugin);
assert.ok(schema.safeParse({command: 'inspect', count: 1}).success);
assert.equal(schema.safeParse({command: 'unknown'}).success, false);
assert.equal(schema.safeParse({command: 'inspect', extra: true}).success, false);
assert.equal(z.toJSONSchema(schema).additionalProperties, false);
const version = cliRequire('zod/package.json').version;
assert.ok(/^4\./.test(version), `Expo CLI resolved unexpected Zod ${version}`);
console.log(`Expo CLI plugin and MCP schemas verified with Zod ${version}`);

// Exercise the parent packages' actual patched build dependencies. These named
// APIs are used by Expo CLI/config, Xcode project generation and release tooling.
const fs = require('node:fs');
const os = require('node:os');
const glob = cliRequire('glob');
const temporary = fs.mkdtempSync(path.join(os.tmpdir(), 'casa-glob-'));
try {
  fs.writeFileSync(path.join(temporary, 'match.txt'), 'fixture');
  assert.deepEqual(glob.globSync('*.txt', {cwd: temporary}), ['match.txt']);
  assert.deepEqual(glob.globSync('*.txt', {cwd: temporary, ignore: ['*.txt']}), []);
} finally { fs.rmSync(temporary, {recursive: true}); }
const configRequire = createRequire(expoRequire.resolve('@expo/config-plugins/package.json'));
const xcodeRequire = createRequire(configRequire.resolve('xcode/package.json'));
assert.match(xcodeRequire('uuid').v4(), /^[0-9a-f-]{36}$/);
const fingerprintRequire = createRequire(expoRequire.resolve('@expo/fingerprint/package.json'));
assert.equal(fingerprintRequire('minimatch').minimatch('src/file.ts', '**/*.ts'), true);
assert.equal(fingerprintRequire('minimatch').minimatch('src/file.ts', '**/*.js'), false);
const googleRequire = createRequire(require.resolve('googleapis/package.json'));
const commonRequire = createRequire(googleRequire.resolve('googleapis-common/package.json'));
assert.match(commonRequire('uuid').v4(), /^[0-9a-f-]{36}$/);
assert.deepEqual(commonRequire('qs').parse('scope=openid&scope=email'), {scope:['openid','email']});
console.log('Patched glob/minimatch/uuid/qs build consumers verified');
