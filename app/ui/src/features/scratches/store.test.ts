import { describe, expect, it } from "vitest";
import { httpRunSource } from "./store";

describe("httpRunSource", () => {
  it("sends a project file or a scratch", () => {
    expect(httpRunSource({ file: "api/users.http", line: "3" })).toEqual({
      file: "api/users.http",
      scratch: "",
      source: "api/users.http",
    });
    expect(httpRunSource({ scratch: "scratch_1.http" })).toEqual({
      file: null,
      scratch: "scratch_1.http",
      source: "scratch://scratch_1.http",
    });
  });

  it("never reads a project file as a scratch", () => {
    // `scratch://x.http` is also a path in the project (`scratch:/x.http`).
    expect(httpRunSource({ file: "scratch://x.http" })).toEqual({
      file: null,
      scratch: "x.http",
      source: "scratch://x.http",
    });
  });
});
