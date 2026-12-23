import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, it } from "node:test";
import { applyServerUpdate, checkServerUpdate } from "../src/update.js";

function git(cwd: string, ...args: string[]): string {
  return execFileSync("git", args, {
    cwd,
    encoding: "utf8",
    env: {
      ...process.env,
      GIT_AUTHOR_NAME: "Gyr Test",
      GIT_AUTHOR_EMAIL: "test@example.invalid",
      GIT_COMMITTER_NAME: "Gyr Test",
      GIT_COMMITTER_EMAIL: "test@example.invalid",
    },
  }).trim();
}

function initRepoPair(dir: string): { remote: string; local: string } {
  const remote = join(dir, "remote.git");
  git(dir, "init", "--bare", "--initial-branch=main", remote);
  const local = join(dir, "local");
  git(dir, "clone", remote, local);
  git(local, "checkout", "-b", "main");
  mkdirSync(join(local, "scripts"), { recursive: true });
  mkdirSync(join(local, "server", "src"), { recursive: true });
  writeFileSync(join(local, "scripts", "update-server.sh"), "#!/usr/bin/env bash\n", "utf8");
  writeFileSync(join(local, "README.md"), "one\n", "utf8");
  writeFileSync(join(local, "server", "src", "app.ts"), "one\n", "utf8");
  git(local, "add", ".");
  git(local, "commit", "-m", "initial");
  git(local, "push", "-u", "origin", "main");
  return { remote, local };
}

describe("Server self-update detection", () => {
  it("reports no release when up to date and detects commits behind upstream", async () => {
    const dir = mkdtempSync(join(tmpdir(), "gyr-server-update-"));
    try {
      const { remote, local } = initRepoPair(dir);
      const upToDate = await checkServerUpdate({ repoDir: local, platform: "linux", inService: true });
      assert.equal(upToDate.release, null);

      // Docs-only changes on the remote do not require a server update.
      const other = join(dir, "other");
      git(dir, "clone", remote, other);
      writeFileSync(join(other, "README.md"), "docs\n", "utf8");
      git(other, "commit", "-am", "docs only");
      git(other, "push");
      const docsOnly = await checkServerUpdate({ repoDir: local, platform: "linux", inService: true });
      assert.equal(docsOnly.release, null);

      // Server commits on the remote do.
      writeFileSync(join(other, "server", "src", "app.ts"), "two\n", "utf8");
      git(other, "commit", "-am", "second change");
      writeFileSync(join(other, "server", "src", "app.ts"), "three\n", "utf8");
      git(other, "commit", "-am", "third change");
      git(other, "push");

      const checked = await checkServerUpdate({ repoDir: local, platform: "linux", inService: true });
      assert.ok(checked.release);
      assert.equal(checked.release.behind, 3);
      assert.equal(checked.release.branch, "main");
      assert.equal(checked.release.channel, "git");
      assert.equal(checked.release.can_apply, true);
      assert.equal("command" in checked.release, false);
      assert.match(checked.release.message ?? "", /3 commits behind origin\/main: third change/);
      assert.notEqual(checked.release.current, checked.release.target);

      writeFileSync(join(local, "notes.txt"), "unrelated");
      git(local, "add", "notes.txt");
      const unrelated = await checkServerUpdate({ repoDir: local, platform: "linux", inService: true });
      assert.equal(unrelated.release?.can_apply, true);

      // Dirty tracked files make auto-apply unavailable but still report the release.
      writeFileSync(join(local, "server", "src", "app.ts"), "local edit\n", "utf8");
      const dirty = await checkServerUpdate({ repoDir: local, platform: "linux", inService: true });
      assert.ok(dirty.release);
      assert.equal(dirty.release.can_apply, false);
      assert.match(dirty.release.message ?? "", /local changes/);
      await assert.rejects(() => applyServerUpdate({ repoDir: local, platform: "linux", inService: true }), /local changes/);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("apply starts the update script in a detached updater and rejects outside a service", async () => {
    const dir = mkdtempSync(join(tmpdir(), "gyr-server-apply-"));
    try {
      const { remote, local } = initRepoPair(dir);
      const other = join(dir, "other");
      git(dir, "clone", remote, other);
      writeFileSync(join(other, "server", "src", "app.ts"), "next\n", "utf8");
      git(other, "commit", "-am", "next change");
      git(other, "push");

      await assert.rejects(
        () => applyServerUpdate({ repoDir: local, platform: "linux", inService: false }),
        /systemd service/,
      );

      let spawned: { root: string; script: string } | undefined;
      const res = await applyServerUpdate({
        repoDir: local,
        platform: "linux",
        inService: true,
        spawnUpdate: async (root, script) => {
          spawned = { root, script };
        },
      });
      assert.equal(res.ok, true);
      assert.ok(spawned);
      assert.equal(spawned.root.replace(/\\/g, "/"), local.replace(/\\/g, "/"));
      assert.match(spawned.script, /scripts[\\/]update-server\.sh$/);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
