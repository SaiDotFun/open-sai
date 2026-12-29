import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";

function yaml(file: string) {
  return Bun.YAML.parse(readFileSync(import.meta.dir + "/" + file, "utf8"));
}

const ci = yaml("workflows/ci.yml").jobs;
const release = yaml("workflows/release.yml").jobs;
const windows = yaml("workflows/native-dist.yml").jobs.windows.steps;
const filters = Bun.YAML.parse(ci.changes.steps.find(s => s.id === "paths").with.filters);

test("the Windows release ZIP passes both migration paths before upload", () => {
  const build = windows.findIndex(s => s.run?.includes("cargo build --locked --release"));
  const replay = windows.findIndex(s => s.uses === "./.github/actions/windows-migration");
  const upload = windows.findIndex(s => s.with?.path === "dist/native/sai-*.zip");
  expect(build).toBeGreaterThanOrEqual(0);
  expect(replay).toBeGreaterThan(build);
  expect(upload).toBeGreaterThan(replay);
  const steps = yaml("actions/windows-migration/action.yml").runs.steps;
  expect(steps[0].with.ref).toBe("a7278b221d06acb4c37d601cb70b61068e5113b9");
  const check = steps.find(s => s.run?.includes("scripts/install_test.py -k windows_native"));
  expect(check.env.SAI_C10B_REQUIRED).toBe("1");
  expect(check.run).toContain("$env:SAI_C10B_WINDOWS_ZIP = (Get-ChildItem dist/native/sai-*.zip).FullName");
});

test("release checks gate packaging on all events and run on guide edits", () => {
  const check = release.tag.steps.find(s => s.run?.includes("pytest -q scripts/native_release_test.py"));
  expect(check).toBeDefined();
  expect(check.if).toBeUndefined();
  expect(release.native.needs).toBe("tag");
  expect(filters.scripts.some(p => new Bun.Glob(p).match("docs/releases/sai-cli-v0.4.1.md"))).toBe(true);
});

test("the Rust job provisions uv before running updater tests", () => {
  const steps = ci.rust.steps;
  const setup = steps.findIndex(s => s.uses?.startsWith("astral-sh/setup-uv@"));
  expect(setup).toBeGreaterThanOrEqual(0);
  expect(steps[setup].with["enable-cache"]).toBe(false);
  expect(steps.findIndex(s => s.run?.includes("cargo nextest run"))).toBeGreaterThan(setup);
});

test("Rust-only changes compile the workspace on Windows", () => {
  expect(filters.rust.some(p => new Bun.Glob(p).match("sai-core/src/storage/sessions.rs"))).toBe(true);
  expect(ci.windows?.if).toBe(ci.rust.if);
  expect(ci.windows["runs-on"]).toContain("windows");
  expect(ci.windows.steps.some(s => s.run?.includes("cargo check --locked --workspace"))).toBe(true);
});
