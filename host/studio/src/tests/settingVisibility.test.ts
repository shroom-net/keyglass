import { expect, it } from "vitest";
import type { SettingField } from "../api/v2Client";
import { isSettingVisible } from "../components/settings/visibility";

const style: SettingField = {
  key: "style",
  label: "Clock Style",
  kind: "select",
  default: "digital",
  options: ["digital", "analog"],
};
const use24h: SettingField = {
  key: "use_24h",
  label: "24-Hour Clock",
  kind: "boolean",
  default: false,
  visible_when: { key: "style", values: ["digital"] },
};
const settings = [style, use24h];

it("shows a setting with no rule", () => {
  expect(isSettingVisible(style, settings, () => undefined)).toBe(true);
});

it("shows a setting while the other setting holds a listed value", () => {
  expect(isSettingVisible(use24h, settings, () => "digital")).toBe(true);
});

it("hides a setting when the other setting holds another value", () => {
  expect(isSettingVisible(use24h, settings, () => "analog")).toBe(false);
});

it("falls back to the other setting's default when nothing is stored", () => {
  expect(isSettingVisible(use24h, settings, () => undefined)).toBe(true);
  const analogDefault = [{ ...style, default: "analog" }, use24h];
  expect(isSettingVisible(use24h, analogDefault, () => undefined)).toBe(false);
});
