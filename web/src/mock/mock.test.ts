import { expect, it } from "vitest";
import { createApi } from "../api/http";
import { createMockBackend } from "./index";

it("speaks the API's paths, with errors in its envelope", async () => {
  const api = createApi(createMockBackend().fetch);
  expect((await api.sessions.list()).length).toBeGreaterThan(3);
  await expect(api.sessions.get("none")).rejects.toMatchObject({ status: 404, code: "not_found" });
  expect((await api.checkpoints.list("c-queue")).length).toBe(0);
  const diff = await api.diff.get("c-queue", { type: "head" });
  expect(diff.is_repo && diff.files.length).toBe(2);
});
