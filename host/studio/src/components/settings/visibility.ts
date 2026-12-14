import type { SettingField } from "../../api/v2Client";

/**
 * Whether a setting should be shown, given its `visible_when` rule and the current values.
 * `getValue` returns the stored value for a key, or undefined to fall back to the field's default.
 */
export function isSettingVisible(
  field: SettingField,
  settings: SettingField[],
  getValue: (key: string) => unknown,
): boolean {
  const cond = field.visible_when;
  if (!cond) return true;
  const current = getValue(cond.key) ?? settings.find((s) => s.key === cond.key)?.default;
  return cond.values.some((v) => v === current);
}
