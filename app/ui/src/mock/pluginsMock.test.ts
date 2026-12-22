import { describe, expect, it } from "vitest";
import { invoke } from "@/ipc";
import "./settingsMock";
import "./pluginsMock";

/** What `forge.commands.execute` asks before it runs an IDE action (decided in Rust). */
const check = (action: string) => invoke<void>("plugin_host_check_command", { pluginId: "example.word-count", action });

describe("plugins mock", () => {
  it("lets a plugin run its own commands and the actions that only show something", async () => {
    await expect(check("example.word-count.show")).resolves.toBeUndefined();
    for (const action of ["GotoFile", "ActivateProjectToolWindow", "ShowSettings"]) {
      await expect(check(action), action).resolves.toBeUndefined();
    }
  });

  it("refuses the other IDE actions without the commands permission", async () => {
    // The Word Count example reads the editor; that grants no action.
    for (const action of ["ReformatCode", "Run", "run.run", "SaveAll", "ExecuteInPyConsoleAction", "example.other.run"]) {
      await expect(check(action), action).rejects.toThrow(/no permission to run the action/);
    }
    await expect(invoke("plugin_host_check_command", { pluginId: "acme.missing", action: "GotoFile" })).rejects.toThrow(/not installed/);
  });
});
