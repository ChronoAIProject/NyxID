const test = require("node:test");
const assert = require("node:assert/strict");
const { mkdtempSync, rmSync } = require("node:fs");
const { tmpdir } = require("node:os");
const path = require("node:path");
const { runNotificationManagerTests } = require("./lib/notification-manager-test");

test("patched Expo notification registry preserves replay, reentrancy and one completion under concurrency", {
  skip: process.platform !== "darwin" && "Requires the macOS Swift Objective-C runtime",
}, (t) => {
  const directory = mkdtempSync(path.join(tmpdir(), "nyx-notification-manager-"));
  try {
    const source = path.resolve(__dirname,
      "../node_modules/expo-notifications/ios/ExpoNotifications/Notifications/NotificationCenterManager.swift");
    const output = runNotificationManagerTests(source, directory);
    for (const proof of ["completion", "selective replay", "reentrancy", "concurrent replay", "concurrent registry"]) {
      assert.ok(output.includes(`PASS: ${proof}`), proof);
    }
    t.diagnostic(output.trim());
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});
