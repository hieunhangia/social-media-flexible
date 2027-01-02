import { describe, expect, it } from "vitest";
import { isValidCookieCodeFormat } from "../lib/cookie-format.ts";

describe("cookie-format", () => {
  it("validates smfc1 prefix format", () => {
    expect(isValidCookieCodeFormat("smfc1:abc")).toBe(true);
    expect(isValidCookieCodeFormat("  smfc1:abc  ")).toBe(true);
    expect(isValidCookieCodeFormat("other1:abc")).toBe(false);
    expect(isValidCookieCodeFormat("abc")).toBe(false);
    expect(isValidCookieCodeFormat("")).toBe(false);
  });
});
