// Makes the npm packages out of `dist/<system>/varuna`: `node npm/pack.mjs [system...]`.
// One name, one version per system (`0.2.0-linux-x64`), and the plain version that picks the right one.
import { execFileSync } from "node:child_process";
import { chmodSync, cpSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";

const SYSTEMS = ["linux-x64", "linux-arm64", "darwin-arm64", "darwin-x64", "win32-x64"];
const OUT = "dist/npm";
// The name on npm. npm/README.md and npm/varuna.mjs mention it too. The command is `varuna`.
const NAME = "varuna-harness";

const run = (program, ...args) => execFileSync(program, args, { encoding: "utf8", maxBuffer: 1 << 28 });
const crates = JSON.parse(run("cargo", "metadata", "--format-version=1", "--locked")).packages;
const varuna = crates.find((crate) => crate.name === "varuna");
const { version, description, license, repository } = varuna;
const common = { name: NAME, description, license, repository: { type: "git", url: `git+${repository}.git` } };

/** The program contains these crates, and most of their licences ask for the text to go along. */
function licenses() {
  const users = new Map();
  for (const crate of crates.filter((crate) => crate !== varuna)) {
    const dir = dirname(crate.manifest_path);
    const files = readdirSync(dir).filter((file) => /^(licen[cs]e|copying|notice|unlicense)/i.test(file));
    const texts = files.map((file) => join(dir, file)).flatMap((path) => {
      try {
        return [readFileSync(path, "utf8").trim()];
      } catch {
        return []; // A folder of licences. The name of the licence is still listed.
      }
    });
    for (const text of texts.length ? texts : [`${crate.license ?? "see its repository"} (no text in the crate)`]) {
      users.set(text, [...(users.get(text) ?? []), `${crate.name} ${crate.version}`]);
    }
  }
  return [...users].map(([text, by]) => `${by.join(", ")}\n\n${text}\n`).join(`\n${"-".repeat(80)}\n\n`);
}

function pack(dir, manifest) {
  writeFileSync(join(dir, "package.json"), `${JSON.stringify(manifest, null, 2)}\n`);
  cpSync("LICENSE", join(dir, "LICENSE"));
  return run("npm", "pack", dir, "--pack-destination", OUT, "--silent").trim();
}

const systems = process.argv.length > 2 ? process.argv.slice(2) : SYSTEMS;
rmSync(OUT, { recursive: true, force: true });
const notices = licenses();
for (const system of systems) {
  const dir = join(OUT, system);
  mkdirSync(join(dir, "licenses"), { recursive: true });
  const program = system.startsWith("win32") ? "varuna.exe" : "varuna";
  cpSync(`dist/${system}/${program}`, join(dir, program));
  chmodSync(join(dir, program), 0o755); // Lost on the way through GitHub.
  cpSync("THIRD_PARTY.md", join(dir, "THIRD_PARTY.md"));
  cpSync("licenses", join(dir, "licenses"), { recursive: true });
  writeFileSync(join(dir, "licenses/rust-crates.txt"), notices);
  const [os, cpu] = system.split("-");
  console.log(pack(dir, { ...common, version: `${version}-${system}`, os: [os], cpu: [cpu] }));
}

const dir = join(OUT, "any");
mkdirSync(dir);
cpSync("npm/varuna.mjs", join(dir, "varuna.mjs"));
cpSync("npm/README.md", join(dir, "README.md"));
console.log(
  pack(dir, {
    ...common,
    version,
    keywords: ["ai", "agent", "coding-agent", "cli", "claude", "codex", "terminal"],
    bin: { varuna: "varuna.mjs" },
    engines: { node: ">=18" },
    os: [...new Set(SYSTEMS.map((system) => system.split("-")[0]))],
    cpu: [...new Set(SYSTEMS.map((system) => system.split("-")[1]))],
    optionalDependencies: Object.fromEntries(
      systems.map((system) => [`varuna-${system}`, `npm:${NAME}@${version}-${system}`]),
    ),
  }),
);
