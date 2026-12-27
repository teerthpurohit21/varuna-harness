#!/usr/bin/env node
// Starts the program that was built for this computer.
import { spawn } from "node:child_process";
import { createRequire } from "node:module";

const windows = process.platform === "win32";
const system = `${process.platform}-${process.arch}`;
let program;
try {
  program = createRequire(import.meta.url).resolve(`varuna-${system}/varuna${windows ? ".exe" : ""}`);
} catch {
  console.error(
    `varuna: the program for ${system} is missing. Install again, without leaving out optional packages: npm install -g varuna-harness`,
  );
  process.exit(1);
}
const args = process.argv.slice(2);

// Node steps aside, so that keys and signals reach the program directly.
if (process.execve && !windows) process.execve(program, [program, ...args], process.env);

// On Windows, and before Node 22.15, it has to stay. The terminal sends Ctrl-C to both, and only the program may act on it.
const child = spawn(program, args, { stdio: "inherit" });
process.on("SIGINT", () => {});
for (const signal of ["SIGTERM", "SIGHUP"]) process.on(signal, () => child.kill(signal));
child.on("error", (error) => {
  console.error(`varuna: ${error.message}`);
  process.exit(1);
});
child.on("exit", (code, signal) => {
  if (!signal) process.exit(code);
  process.removeAllListeners(signal);
  process.kill(process.pid, signal);
});
