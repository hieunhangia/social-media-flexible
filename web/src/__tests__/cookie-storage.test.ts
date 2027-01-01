import { beforeEach, describe, expect, it } from "vitest";
import {
  COOKIE_STORAGE_KEY,
  clearStoredCookieCode,
  decodeCookieCodeSummary,
  getStoredCookieCode,
  isValidCookieCodeFormat,
  setStoredCookieCode,
} from "../lib/cookie-storage.ts";

function encodeBase64Url(text: string): string {
  const bytes = new TextEncoder().encode(text);
  let binary = "";
  for (const b of bytes) {
    binary += String.fromCharCode(b);
  }
  return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

describe("cookie-storage", () => {
  beforeEach(() => {
    window.localStorage.clear();
  });

  it("gets, sets, trims, and clears stored cookie codes", () => {
    expect(getStoredCookieCode()).toBe("");
    expect(setStoredCookieCode("  smfc1:abc  ")).toBe("smfc1:abc");
    expect(window.localStorage.getItem(COOKIE_STORAGE_KEY)).toBe("smfc1:abc");
    expect(getStoredCookieCode()).toBe("smfc1:abc");

    expect(setStoredCookieCode("   ")).toBe("");
    expect(window.localStorage.getItem(COOKIE_STORAGE_KEY)).toBeNull();

    setStoredCookieCode("smfc1:xyz");
    clearStoredCookieCode();
    expect(getStoredCookieCode()).toBe("");
  });

  it("validates smfc1 prefix format", () => {
    expect(isValidCookieCodeFormat("smfc1:abc")).toBe(true);
    expect(isValidCookieCodeFormat("  smfc1:abc  ")).toBe(true);
    expect(isValidCookieCodeFormat("other1:abc")).toBe(false);
    expect(isValidCookieCodeFormat("abc")).toBe(false);
    expect(isValidCookieCodeFormat("")).toBe(false);
  });

  it("decodes summary for domains array and cookie-derived domains and returns null for stubs", () => {
    const multiPayload = {
      v: 1,
      domains: ["youtube.com", "facebook.com"],
      cookies: [
        { domain: ".youtube.com", name: "SID", value: "1" },
        { domain: ".youtube.com", name: "HSID", value: "2" },
        { domain: ".facebook.com", name: "c_user", value: "3" },
      ],
    };
    expect(decodeCookieCodeSummary(`smfc1:${encodeBase64Url(JSON.stringify(multiPayload))}`)).toEqual(
      {
        domains: ["youtube.com", "facebook.com"],
        count: 3,
      },
    );

    const derivedPayload = {
      v: 1,
      cookies: [{ domain: ".tiktok.com", name: "sessionid", value: "x" }],
    };
    expect(
      decodeCookieCodeSummary(`smfc1:${encodeBase64Url(JSON.stringify(derivedPayload))}`),
    ).toEqual({
      domains: ["tiktok.com"],
      count: 1,
    });

    expect(decodeCookieCodeSummary("smfc1:valid-test-cookie")).toBeNull();
    expect(decodeCookieCodeSummary("invalid")).toBeNull();
  });
});
