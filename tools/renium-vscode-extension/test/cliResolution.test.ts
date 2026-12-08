import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import { test } from "node:test";

import {
  bundledReniumCliPath,
  resolveReniumCliPath,
} from "../src/cliResolution";

test("CLI resolution does not inspect PATH when the configured or bundled binary exists", () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "renium-local-resolution-"));
  const bundled = bundledReniumCliPath(root);
  fs.mkdirSync(path.dirname(bundled), { recursive: true });
  fs.writeFileSync(bundled, "binary");
  try {
    for (const configuredPath of [undefined, bundled]) {
      const options = {
        configuredPath,
        extensionRoot: root,
        get pathValue(): string { throw new Error("PATH must not be inspected"); },
      };
      assert.equal(resolveReniumCliPath(options), bundled);
    }
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test("CLI resolution falls back to PATH lookup and default binary name when absent", () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "renium-path-resolution-"));
  const binDir = path.join(root, "bin");
  const binaryName = process.platform === "win32" ? "renium.exe" : "renium";
  const inPath = path.join(binDir, binaryName);
  fs.mkdirSync(binDir, { recursive: true });
  fs.writeFileSync(inPath, "binary");
  fs.chmodSync(inPath, 0o755);
  try {
    assert.equal(
      resolveReniumCliPath({
        extensionRoot: path.join(root, "missing-ext"),
        pathValue: binDir,
        pathExtValue: ".EXE",
      }),
      inPath,
    );
    assert.equal(
      resolveReniumCliPath({
        pathValue: path.join(root, "empty"),
        pathExtValue: ".EXE",
      }),
      binaryName,
    );
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});
