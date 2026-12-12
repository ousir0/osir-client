/** @vitest-environment jsdom */
import "@testing-library/jest-dom/vitest";

import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
} from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ModelSelection } from "@/features/osir/ModelSelection";
import {
  buildConnection,
  setCodexModels,
} from "@/features/osir/providerConfig";
import { fetchModelsForConfig } from "@/lib/api/model-fetch";
import { parse } from "smol-toml";

vi.mock("@/lib/api/model-fetch", () => ({ fetchModelsForConfig: vi.fn() }));

function provider() {
  return buildConnection("codex", {
    name: "Fixture",
    baseUrl: "https://example.test/v1",
    apiKey: "fixture-key",
    model: "model-a",
    protocol: "openai_responses",
  });
}

function result(...ids: string[]) {
  return ids.map((id) => ({ id, ownedBy: null }));
}

async function click(role: "button" | "checkbox", name: string) {
  await act(async () => {
    fireEvent.click(screen.getByRole(role, { name }));
  });
}

function visibleModels() {
  return screen
    .getAllByRole("checkbox")
    .map((checkbox) => checkbox.parentElement?.textContent);
}

describe("Codex model refresh", () => {
  beforeEach(() => vi.mocked(fetchModelsForConfig).mockReset());
  afterEach(cleanup);

  it("replaces and reorders the directory, keeps the default and respects draft exclusions", async () => {
    const saved = setCodexModels(provider(), ["model-a", "old"], "model-a");
    saved.settingsConfig.modelCatalog.models[0].displayName = "Fixture A";
    vi.mocked(fetchModelsForConfig)
      .mockResolvedValueOnce(
        result("new-c", "new-b", "model-a", "gpt-image-2", "new-c"),
      )
      .mockResolvedValueOnce(result("new-d", "new-b", "model-a", "new-c"));
    const onSave = vi.fn().mockResolvedValue(undefined);
    render(
      <ModelSelection
        provider={saved}
        disabled={false}
        preview={false}
        onSave={onSave}
      />,
    );

    await click("button", "获取模型");
    expect(visibleModels()).toEqual(["new-c", "new-b", "model-a"]);
    for (const model of screen.getAllByRole("checkbox"))
      expect(model).toBeChecked();
    await click("checkbox", "new-b");
    await click("button", "移除模型 new-c");
    await click("button", "获取模型");
    expect(visibleModels()).toEqual(["new-d", "new-b", "model-a"]);
    expect(screen.getByRole("checkbox", { name: "new-b" })).not.toBeChecked();
    expect(screen.getByRole("checkbox", { name: "new-d" })).toBeChecked();
    await click("button", "保存模型选择");
    const next = onSave.mock.calls[0][0];
    expect(next.settingsConfig.modelCatalog.models).toEqual([
      { model: "new-d" },
      { model: "model-a", displayName: "Fixture A" },
    ]);
    expect(parse(next.settingsConfig.config).model).toBe("model-a");
  });

  it("uses the first available default, clears the withdrawn review model, and retains the last successful refresh", async () => {
    const saved = setCodexModels(provider(), ["model-a", "review"], "model-a");
    saved.settingsConfig.modelCatalog.autoReviewModel = "review";
    vi.mocked(fetchModelsForConfig)
      .mockResolvedValueOnce(result("new-b", "new-c"))
      .mockRejectedValueOnce(new Error("fixture-sensitive"))
      .mockResolvedValueOnce([]);
    const onSave = vi.fn().mockResolvedValue(undefined);
    render(
      <ModelSelection
        provider={saved}
        disabled={false}
        preview={false}
        onSave={onSave}
      />,
    );

    await click("button", "获取模型");
    expect(screen.getByText(/审批模型已不可用/)).toBeInTheDocument();
    await click("button", "获取模型");
    expect(screen.getByRole("alert")).toHaveTextContent("保留最近成功目录");
    expect(screen.getByRole("alert")).not.toHaveTextContent(
      "fixture-sensitive",
    );
    await click("button", "获取模型");
    expect(screen.getByRole("alert")).toHaveTextContent("服务未返回模型");
    expect(visibleModels()).toEqual(["new-b", "new-c"]);
    await click("button", "保存模型选择");
    const next = onSave.mock.calls[0][0];
    expect(next.settingsConfig.modelCatalog.autoReviewModel).toBeUndefined();
    expect(parse(next.settingsConfig.config).model).toBe("new-b");
  });
});
