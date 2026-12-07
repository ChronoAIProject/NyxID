#!/usr/bin/env node
const { execFileSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const env = {
  ...process.env, CI: '1', APP_ENV: 'dev',
  DEV_API_BASE_URL: 'https://staging-api.nyxid.ai/api/v1',
  DEV_FRONTEND_URL: 'https://staging.nyxid.ai',
  DEV_IOS_BUNDLE_ID: 'dev.nyxid.bundlecheck', DEV_ANDROID_PACKAGE: 'dev.nyxid.bundlecheck',
  DEV_IOS_BUILD_NUMBER: '1', DEV_ANDROID_VERSION_CODE: '1',
};
const report = {commit: execFileSync('git', ['rev-parse', 'HEAD'], {encoding: 'utf8'}).trim(), platforms: {}};
for (const platform of ['ios', 'android']) {
  const output = path.join('dist', `casa-${platform}`);
  execFileSync('pnpm', ['exec', 'expo', 'export', '--platform', platform, '--output-dir', output,
    '--source-maps', '--no-bytecode', '--max-workers', '2'], {env, stdio: 'inherit'});
  const sources = new Set();
  function visit(dir) {
    for (const entry of fs.readdirSync(dir, {withFileTypes: true})) {
      const file = path.join(dir, entry.name);
      if (entry.isDirectory()) visit(file);
      else if (file.endsWith('.map')) {
        const map = JSON.parse(fs.readFileSync(file, 'utf8'));
        for (const source of map.sources ?? []) sources.add(source.replaceAll('\\', '/'));
      }
    }
  }
  visit(output);
  if (!sources.size) throw new Error(`${platform} has no bundle source map`);
  const modules = [...sources].sort();
  // Expo installs this native module loader as the Metro runtime prelude.
  // It contains no CLI commands, Node APIs, schema parser or image parser.
  const runtimePrelude = '/node_modules/@expo/cli/build/metro-require/require.js';
  const allowedRuntimeModules = modules.filter(source => source === runtimePrelude);
  const unexpected = modules.filter(source => source !== runtimePrelude &&
    /node_modules\/(?:@expo\/cli|image-size|zod\/v3)\//.test(source));
  report.platforms[platform] = {sourceCount: modules.length, sources: modules, allowedRuntimeModules, unexpected};
}
fs.writeFileSync('dist/casa-bundle-modules.json', JSON.stringify(report, null, 2)+'\n');
for (const [platform, result] of Object.entries(report.platforms)) {
  if (result.unexpected.length) throw new Error(`${platform} includes unexpected dependencies: ${result.unexpected.join(', ')}`);
}
console.log('iOS and Android production-mode JS bundles and source module inventories verified.');
