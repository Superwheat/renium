import childProcess from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const repository = path.resolve(import.meta.dirname, "..", "..", "..");
const packageFiles = path.join(repository, "tools", "renium", "package");
const temporary = fs.mkdtempSync(path.join(os.tmpdir(), "renium-launcher-smoke-"));
const expected = "f|Workspace";

const run = (command, args, env) => {
  const output = childProcess.execFileSync(command, args, {
    cwd: packageFiles,
    env: { ...process.env, ...env },
    encoding: "utf8",
  }).trim();
  if (output !== expected) {
    throw new Error(`${command} did not forward CLI arguments: ${output}`);
  }
};

const checkInstaller = () => {
  const root = path.join(temporary, "package");
  const program = path.join(root, "renium");
  fs.mkdirSync(root);
  for (const file of ["install.sh", "rbx"]) {
    fs.copyFileSync(path.join(packageFiles, file), path.join(root, file));
  }
  const install = (home, shell, ...args) => {
    const { status, stdout, stderr } = childProcess.spawnSync("sh", [path.join(root, "install.sh"), ...args], {
      env: { HOME: home, SHELL: shell, PATH: "/usr/bin:/bin" },
      encoding: "utf8",
    });
    return `${status} ${stdout}${stderr}`;
  };
  const expectText = (text, ...parts) => {
    for (const part of parts) {
      if (!text.includes(part)) throw new Error(`the installer did not say "${part}": ${text}`);
    }
  };
  fs.writeFileSync(program, "#!/no/such/loader\n", { mode: 0o755 });
  const refused = path.join(temporary, "refused home");
  fs.mkdirSync(refused);
  expectText(install(refused, "/bin/bash"), "1 ", "Renium of this package does not start on this system. It needs glibc 2.28");
  fs.writeFileSync(program, "#!/bin/sh\necho renium 9.9.9\n", { mode: 0o755 });
  const line = 'export PATH="$HOME/.renium/bin:$PATH"\n';
  for (const [shell, file, before] of [
    ["bash", ".bashrc", "alias a=b\n"],
    ["zsh", ".zshrc", "alias a=b\n"],
    ["fish", ".config/fish/conf.d/renium.fish", undefined],
  ]) {
    const home = path.join(temporary, `${shell} home`);
    const profile = path.join(home, file);
    fs.mkdirSync(home);
    if (before) fs.writeFileSync(profile, before);
    expectText(install(home, `/bin/${shell}`), "0 ", "Renium 9.9.9 was installed", "Open a new terminal to use rbx.");
    expectText(install(home, `/bin/${shell}`), "0 ");
    const text = fs.readFileSync(profile, "utf8");
    if (before ? text !== `${before}\n${line}` : !text.includes('"$HOME/.renium/bin" $PATH')) {
      throw new Error(`${file} does not put rbx on PATH once: ${text}`);
    }
    expectText(install(home, `/bin/${shell}`, "--uninstall"), "0 ", "Renium was uninstalled.");
    const left = fs.readdirSync(home, { recursive: true, withFileTypes: true }).filter((entry) => !entry.isDirectory());
    if (left.map((entry) => entry.name).join() !== (before ? file : "") || (before && fs.readFileSync(profile, "utf8") !== before)) {
      throw new Error(`the installer left ${left.map((entry) => entry.name)} behind in ${shell}`);
    }
  }
  // The one who installs chooses an editor, none or to leave, before anything is installed.
  const home = path.join(temporary, "choosing home");
  const editors = path.join(temporary, "editors");
  fs.mkdirSync(home);
  fs.mkdirSync(editors);
  fs.writeFileSync(path.join(editors, "codium"), "#!/bin/sh\necho 1.0.0 x64\n", { mode: 0o755 });
  const choose = (input) => {
    const { status, stdout } = childProcess.spawnSync("sh", [path.join(root, "install.sh"), "--interactive"], {
      env: { HOME: home, SHELL: "/bin/bash", PATH: `${editors}:/usr/bin:/bin` },
      encoding: "utf8",
      input,
    });
    return `${status} ${stdout}`;
  };
  const left = choose("many\n0\n");
  expectText(left, "3 ", "VSCodium\n", ". Nowhere: only rbx and the Studio plugin\n0. Exit\n", "Enter a number from 0 to ", "Installation cancelled.");
  if (fs.existsSync(path.join(home, ".renium"))) throw new Error("leaving the installer installed Renium");
  const nowhere = left.match(/(\d+)\. Nowhere/)[1];
  expectText(choose(`${nowhere}\n`), "0 ", "Renium 9.9.9 was installed");
};

/** What an installer fetches on such a system, where no download has the digest it should. */
const fetchedOn = (system, machine, script, ...args) => {
  const root = fs.mkdtempSync(path.join(temporary, "system-"));
  const home = path.join(root, "home");
  const stubs = path.join(root, "programs");
  const fetched = path.join(root, "fetched");
  fs.mkdirSync(home);
  fs.mkdirSync(stubs);
  const program = (name, text) => fs.writeFileSync(path.join(stubs, name), `#!/bin/sh\n${text}\n`, { mode: 0o755 });
  const assets = ["windows-x64", "linux-x64", "linux-arm64", "macos-x64", "macos-arm64"].map((build) =>
    `{"url": "https://example.com/renium-9.9.9-${build}.zip",\n"sha256": "${"0".repeat(64)}"}`);
  fs.writeFileSync(path.join(root, "manifest"), `{"version": "9.9.9",\n"artifacts": [${assets.join(",\n")}]}\n`);
  // A terminal under Rosetta calls an Apple Silicon Mac x86_64.
  program("uname", `[ "$1" = -s ] && echo ${system} || echo ${machine.split(" ")[0]}`);
  program("sysctl", `[ "$2" = hw.optional.arm64 ] && echo ${/arm64|Rosetta/.test(machine) ? 1 : 0}`);
  program("curl", `echo "$2" >> "${fetched}"; case "$2" in *.json) cat "${root}/manifest" ;; *) echo damaged ;; esac > "$4"`);
  const { status, stdout, stderr } = childProcess.spawnSync("sh", [script, ...args.map((arg) => arg === "HOME" ? home : arg)], {
    env: { HOME: home, SHELL: "/bin/sh", PATH: `${stubs}:/usr/bin:/bin:/usr/sbin:/sbin`, TMPDIR: root },
    encoding: "utf8",
  });
  const left = fs.readdirSync(home, { recursive: true, withFileTypes: true }).filter((entry) => !entry.isDirectory());
  if (status !== 1 || !stderr.includes("failed SHA-256 verification") || left.length) {
    throw new Error(`a damaged download for ${system} ${machine} was not refused: ${status} ${stdout}${stderr}${left.map((entry) => entry.name)}`);
  }
  const [manifest, archive, ...more] = fs.readFileSync(fetched, "utf8").trim().split("\n").map((url) => url.replace("https://github.com/Superwheat/renium/releases/download/v9.9.9/", ""));
  if (manifest !== "update-manifest.json" || more.length) throw new Error(`the installer fetched ${manifest} ${archive} ${more}`);
  return archive;
};

const checkDownloads = () => {
  for (const [system, machine, build] of [
    ["Darwin", "arm64", "macos-arm64"],
    ["Darwin", "x86_64", "macos-x64"],
    ["Darwin", "x86_64 of Rosetta", "macos-arm64"],
    ["Linux", "x86_64", "linux-x64"],
    ["Linux", "aarch64", "linux-arm64"],
  ]) {
    const archive = fetchedOn(system, machine, path.join(packageFiles, "install.sh"), "9.9.9");
    if (archive !== `renium-9.9.9-${build}.zip`) throw new Error(`${system} ${machine} gets ${archive}`);
  }
};

/** The installer for a Mac takes both kinds of Mac and fetches what the archive's own installer does. */
const checkMacPackage = () => {
  const file = path.join(temporary, "Install-Renium.pkg");
  childProcess.execFileSync("sh", [path.join(repository, "tools", "build-macos-launcher.sh"), "9.9.9", file], { stdio: "pipe" });
  const opened = path.join(temporary, "opened");
  childProcess.execFileSync("pkgutil", ["--expand", file, opened]);
  const distribution = fs.readFileSync(path.join(opened, "Distribution"), "utf8");
  if (!distribution.includes('hostArchitectures="arm64,x86_64"')) throw new Error(distribution);
  const script = path.join(opened, "setup.pkg", "Scripts", "postinstall");
  const archive = fetchedOn("Darwin", "arm64", script, file, "HOME");
  if (archive !== "renium-9.9.9-macos-arm64.zip") throw new Error(`the package fetches ${archive}`);
};

const hasCommand = (command) => childProcess.spawnSync(
  process.platform === "win32" ? "where.exe" : "sh",
  process.platform === "win32" ? [command] : ["-c", `command -v ${command}`],
  { stdio: "ignore" },
).status === 0;

try {
  if (process.platform === "win32") {
    fs.writeFileSync(path.join(temporary, "fixture-asset"), "Renium installer fixture\n");
    childProcess.execFileSync(hasCommand("pwsh.exe") ? "pwsh.exe" : "powershell.exe", [
      "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", path.join(repository, "tools", "renium", "tests", "installer-manifest.ps1"),
      "-Installer", path.join(packageFiles, "install.ps1"), "-Fixture", temporary,
    ], { stdio: "inherit" });
    const stub = path.join(temporary, "renium-stub.cmd");
    fs.writeFileSync(stub, "@echo off\r\necho %1^|%2\r\n");
    const launcher = path.join(packageFiles, "rbx.cmd");
    // Luau keeps what cmd.exe itself would read otherwise.
    const luau = "return 1 < 2 and 'a|b & c > d ^ e %PATH% !x!'";
    const shown = path.join(temporary, "shown.cjs");
    fs.writeFileSync(shown, "console.log(process.argv.at(-1)); process.exit(0)");
    const received = childProcess.execFileSync("cmd.exe", ["/d", "/s", "/c", `"rbx.cmd l "${luau.replace("%PATH%", "%%NOT_SET%%")}""`], {
      cwd: packageFiles,
      env: { ...process.env, RENIUM_CLI: process.execPath, NODE_OPTIONS: `--require "${shown.replaceAll("\\", "/")}"` },
      encoding: "utf8",
      windowsVerbatimArguments: true,
    }).trim();
    if (received !== luau.replace("%PATH%", "%%NOT_SET%%")) throw new Error(`rbx.cmd changed the Luau: ${received}`);
    run("cmd.exe", ["/d", "/c", "rbx.cmd f Workspace"], { RENIUM_CLI: stub });
    run("powershell.exe", ["-NoProfile", "-Command", `& '${launcher}' f Workspace`], { RENIUM_CLI: stub });
    if (hasCommand("pwsh.exe")) {
      run("pwsh.exe", ["-NoProfile", "-Command", `& '${launcher}' f Workspace`], { RENIUM_CLI: stub });
    }
  } else {
    const stub = path.join(temporary, "renium");
    fs.writeFileSync(stub, "#!/bin/sh\nprintf '%s|%s\\n' \"$1\" \"$2\"\n");
    fs.chmodSync(stub, 0o755);
    const launcher = path.join(packageFiles, "rbx");
    run("bash", [launcher, "f", "Workspace"], { RENIUM_CLI: stub });
    if (hasCommand("zsh")) {
      run("zsh", [launcher, "f", "Workspace"], { RENIUM_CLI: stub });
    }

    const installed = path.join(temporary, "installed");
    const stable = path.join(temporary, "stable");
    fs.mkdirSync(installed);
    fs.mkdirSync(stable);
    fs.copyFileSync(launcher, path.join(installed, "rbx"));
    fs.copyFileSync(stub, path.join(installed, "renium"));
    fs.chmodSync(path.join(installed, "rbx"), 0o755);
    fs.chmodSync(path.join(installed, "renium"), 0o755);
    run(path.join(installed, "rbx"), ["f", "Workspace"], { RENIUM_CLI: "", PATH: "/no/programs" });
    fs.symlinkSync(path.join(installed, "rbx"), path.join(stable, "rbx"));
    fs.mkdirSync(path.join(stable, "renium"));
    run(path.join(stable, "rbx"), ["f", "Workspace"], {
      RENIUM_CLI: "",
      XDG_DATA_HOME: path.join(temporary, "missing-data-home"),
    });
    run("env", ["-u", "HOME", path.join(stable, "rbx"), "f", "Workspace"], { RENIUM_CLI: "" });
    if (process.platform === "linux") {
      checkInstaller();
      checkDownloads();
    } else {
      checkMacPackage();
    }
  }
} finally {
  fs.rmSync(temporary, { recursive: true, force: true });
}

console.log("Renium launcher smoke test passed");
