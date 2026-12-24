import { describe, expect, it, vi } from "vitest";
import type { HubConnection } from "../src/connection.js";
import { screenOpenRequest } from "../src/screen-open-request.js";

const fixture = () => ({ identity: { deviceId: "viewer", hubPublicKey: "host" } });

describe("explicit remote screen entry", () => {
  it("binds a single click to the same connection, Host, and device", () => {
    const source = fixture(), connection = source as HubConnection;
    const click = screenOpenRequest(connection, true);
    expect(click.take()).toBe(true);
    expect(click.take()).toBe(false);
    expect(click.validFor(connection)).toBe(true);
    expect(click.validFor(fixture() as HubConnection)).toBe(false);
    source.identity.deviceId = "other";
    expect(click.validFor(connection)).toBe(false);
    source.identity.deviceId = "viewer";
    source.identity.hubPublicKey = "other";
    expect(click.validFor(connection)).toBe(false);
  });

  it("expires before a late first frame can take control", () => {
    const clock = vi.spyOn(performance, "now").mockReturnValue(100);
    try {
      const connection = fixture() as HubConnection;
      const request = screenOpenRequest(connection, true);
      expect(request.take()).toBe(true);
      clock.mockReturnValue(15_100);
      expect(request.validFor(connection)).toBe(false);
      expect(screenOpenRequest(connection, false).control).toBe(false);
    } finally {
      clock.mockRestore();
    }
  });
});
