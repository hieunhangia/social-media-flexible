import { ext } from "./browser-api.js";

ext.runtime.onInstalled.addListener(() => {
  console.log("flexible-social-dl companion installed");
});
