// Publishes the packages in a folder: `node npm/publish.mjs dist/npm`.
// What is on npm already is left out, so it can run again after a failure.
import { execFileSync } from "node:child_process";
import { readdirSync } from "node:fs";
import { join } from "node:path";

const dir = process.argv[2] ?? "dist/npm";

function isPublished(name, version) {
  try {
    execFileSync("npm", ["view", `${name}@${version}`, "version"], { stdio: "ignore" });
    return true;
  } catch {
    return false; // Also without a connection, and then publishing fails and says so.
  }
}

const packages = readdirSync(dir)
  .filter((file) => file.endsWith(".tgz"))
  .map((file) => {
    const path = join(dir, file);
    return { path, ...JSON.parse(execFileSync("tar", ["xzOf", path, "package/package.json"], { encoding: "utf8" })) };
  })
  .sort((a, b) => Boolean(a.bin) - Boolean(b.bin)); // The programs first: the starter asks for them.
if (!packages.length) throw new Error(`no packages in ${dir}: run node npm/pack.mjs first`);

for (const { path, name, version, bin } of packages) {
  if (isPublished(name, version)) {
    console.log(`${name}@${version} is there already`);
    continue;
  }
  const tag = bin ? "latest" : version.slice(version.indexOf("-") + 1);
  execFileSync("npm", ["publish", `./${path}`, "--tag", tag, "--access", "public"], { stdio: "inherit" });
}
