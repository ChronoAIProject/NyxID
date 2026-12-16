const { execFileSync } = require("node:child_process");
const path = require("node:path");

// Compile the installed source unchanged; only the framework types are doubles.
function runNotificationManagerTests(source, directory) {
  const fixtures = path.resolve(__dirname, "../../tests/notification-manager");
  const flags = [
    "-swift-version", "5", "-g", "-sanitize=thread",
    "-module-cache-path", path.join(directory, "module-cache"),
  ];
  const run = (command, args) => execFileSync(command, args, {
    encoding: "utf8",
    timeout: 60_000,
    env: { ...process.env, TSAN_OPTIONS: "halt_on_error=1" },
    maxBuffer: 4 * 1024 * 1024,
  });
  for (const module of ["ExpoModulesCore", "UserNotifications"]) {
    run("swiftc", [
      ...flags, "-emit-library", "-emit-module", "-module-name", module,
      "-emit-module-path", path.join(directory, `${module}.swiftmodule`),
      path.join(fixtures, `${module}.swift`),
      "-o", path.join(directory, `lib${module}.dylib`),
    ]);
  }
  const binary = path.join(directory, "notification-manager-tests");
  run("swiftc", [
    ...flags, "-I", directory, "-L", directory,
    "-lExpoModulesCore", "-lUserNotifications",
    "-Xlinker", "-rpath", "-Xlinker", directory,
    source, path.join(fixtures, "NotificationManagerTests.swift"),
    "-o", binary,
  ]);
  return run(binary, []);
}

module.exports = { runNotificationManagerTests };
