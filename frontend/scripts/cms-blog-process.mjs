import { spawn } from "node:child_process";

export function runCommand(executable, args, options) {
  return new Promise((resolve, reject) => {
    const child = spawn(executable, args, { ...options, stdio: "inherit" });
    const interrupt = () => child.kill("SIGINT"), terminate = () => child.kill("SIGTERM");
    const cleanup = () => { process.removeListener("SIGINT", interrupt); process.removeListener("SIGTERM", terminate); };
    process.on("SIGINT", interrupt); process.on("SIGTERM", terminate);
    child.once("error", () => { cleanup(); reject(new Error("CMS_BUILD_START_FAILED")); });
    child.once("exit", (code) => { cleanup(); if (code === 0) resolve(); else reject(new Error("CMS_BUILD_FAILED")); });
  });
}
