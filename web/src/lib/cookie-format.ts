export function isValidCookieCodeFormat(code: string): boolean {
  return code.trim().startsWith("smfc1:");
}
