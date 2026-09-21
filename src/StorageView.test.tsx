import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import StorageView from "./StorageView";
import type { Dashboard } from "./lib/types";

const data = {
  accounts: [], cacheLimit: 25 * 1024 ** 3, storedBytes: 0,
} as unknown as Dashboard;

describe("storage and sync screen", () => {
  it("renders a useful empty state without exposing a recovery key", () => {
    const html = renderToStaticMarkup(<StorageView data={data} onRefresh={() => {}} onCacheCleared={() => {}} />);
    expect(html).toContain("Storage &amp; sync");
    expect(html).toContain("Connect a Telegram account");
    expect(html).toContain("Clear cache now");
    expect(html).toContain('type="password"');
    expect(html).not.toContain('class="recovery-export"');
  });
  it("shows disconnected accounts and explains originals are excluded", () => {
    const account = { id: "a", name: "Personal", connected: false } as Dashboard["accounts"][number];
    const html = renderToStaticMarkup(<StorageView data={{...data, accounts:[account]}} onRefresh={() => {}} onCacheCleared={() => {}} />);
    expect(html).toContain("Disconnected");
    expect(html).toContain("Original files and completed downloads");
    expect(html).toContain("Space reserved for running uploads");
  });
});
