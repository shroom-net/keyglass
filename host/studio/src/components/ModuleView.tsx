import type React from "react";
import { useEffect, useState } from "react";
import { toDaemonError } from "../api/daemonError";
import { keymapApi } from "../api/keymapApi";
import { installModuleUpdate, type PreparedModuleUpdate, prepareModuleUpdate, updateTitle } from "../api/moduleUpdate";
import {
  type ActiveProfileState,
  type DisclosureReport,
  type MediaLibraryFile,
  type ModuleUpdateInfo,
  type UpdateDisclosureDiff,
  type V2ModuleRecord,
  v2Client,
} from "../api/v2Client";
import { BindingImportPanel } from "./BindingImportPanel";
import { KeyboardSurface, type SurfaceKeyGeom } from "./KeyboardSurface";
import { type ActionTrigger, actionTriggers } from "./keymap/describeKeymap";
import { ModuleDisclosureReview } from "./ModuleDisclosureReview";
import { useNotify } from "./Notifications";
import { ListSettingEditor } from "./settings/ListSettingEditor";
import { SettingControl } from "./settings/SettingControl";
import { isSettingVisible } from "./settings/visibility";

interface ModuleViewProps {
  mod: V2ModuleRecord;
  keys: SurfaceKeyGeom[];
  activeProfile?: ActiveProfileState | null;
  pickFile?: (title: string) => Promise<string | null>;
  onUpdated: () => Promise<void>;
  onOpenKeymap: (focusKey?: number) => void;
  /** Opens the keymap editor with this action (`module.action`) chosen, ready to bind to a key. */
  onBindAction?: (actionId: string) => void;
  onOpenProfile?: (profileId: string) => void;
  onUninstalled?: () => void;
}

export const ModuleView: React.FC<ModuleViewProps> = ({
  mod,
  keys,
  activeProfile,
  pickFile,
  onUpdated,
  onOpenKeymap,
  onBindAction,
  onOpenProfile,
  onUninstalled,
}) => {
  const [showPreview, setShowPreview] = useState(
    mod.manifest.category === "background" || mod.manifest.category === "effect",
  );
  const [previewTick, setPreviewTick] = useState(0);
  const [showLogs, setShowLogs] = useState(false);
  const [logs, setLogs] = useState<Array<{ timestamp_ms: number; level: string; message: string }>>([]);
  const [readme, setReadme] = useState<string | null>(null);
  const [mediaFiles, setMediaFiles] = useState<MediaLibraryFile[]>([]);
  const [boundByActionId, setBoundByActionId] = useState<Record<string, { keyIndex: number; layer: number }>>({});
  /** Actions a key runs when held or double-tapped, or keys pressed together run. */
  const [triggeredByActionId, setTriggeredByActionId] = useState<Record<string, ActionTrigger>>({});
  const [statusError, setStatusError] = useState<string | null>(null);
  const notify = useNotify();
  const [busyOp, setBusyOp] = useState<string | null>(null);
  const [availUpdate, setAvailUpdate] = useState<ModuleUpdateInfo | null>(null);
  const [updateReview, setUpdateReview] = useState<PreparedModuleUpdate | null>(null);
  const [migrateReview, setMigrateReview] = useState<{
    dest: string;
    inspectToken: string;
    disclosure: DisclosureReport;
    updateDiff?: UpdateDisclosureDiff | null;
  } | null>(null);

  // biome-ignore lint/correctness/useExhaustiveDependencies: a new manifest version means the module was just updated; check again.
  useEffect(() => {
    setShowPreview(mod.manifest.category === "background" || mod.manifest.category === "effect");
    setShowLogs(false);

    setReadme(null);
    setAvailUpdate(null);
    if (mod.tier === "installed") {
      let alive = true;
      void v2Client
        .checkModuleUpdates()
        .then((res) => {
          if (!alive) return;
          const match = (res.updates ?? []).find(
            (u) => u.id === mod.id && (u.has_update || u.deprecated || u.moved_to || u.replaced_by),
          );
          setAvailUpdate(match ?? null);
        })
        .catch(() => {});
      return () => {
        alive = false;
      };
    }
  }, [mod.id, mod.tier, mod.manifest.version, mod.manifest.category]);

  useEffect(() => {
    if (mod.manifest.settings.some((s) => s.kind === "file" || s.fields?.some((f) => f.kind === "file"))) {
      void v2Client
        .listMediaLibrary()
        .then((r) => setMediaFiles(r.files))
        .catch(() => {});
    }
  }, [mod.manifest.settings]);

  // Check which of this module's advertised `[[actions]]` are currently bound to physical QMK keys!
  // biome-ignore lint/correctness/useExhaustiveDependencies: previewTick is this page's "settings changed" signal; recheck then.
  useEffect(() => {
    if ((mod.manifest.actions ?? []).length === 0) return;
    let alive = true;
    void Promise.all([
      v2Client.getBusRetained("system/actions"),
      v2Client.getBusRetained("keyboard/resolved_keys"),
      keymapApi.get().catch(() => null),
    ])
      .then(([saRes, rkRes, keymap]) => {
        if (!alive) return;
        const slots = (saRes.messages[0]?.payload as { slots?: Record<string, { action_id: string; keycode: number }> })
          ?.slots;
        const rkKeys = (rkRes.messages[0]?.payload as { keys?: Array<{ keycode: number; source_layer: number }> })
          ?.keys;
        if (!slots) return;
        const kcToAction = new Map<number, string>();
        for (const entry of Object.values(slots)) {
          if (typeof entry.keycode === "number" && entry.action_id) {
            kcToAction.set(entry.keycode, entry.action_id);
          }
        }
        if (keymap) {
          const keyIndexAt = (row: number, col: number) => keys.find((k) => k.row === row && k.col === col)?.index;
          const triggered: Record<string, ActionTrigger> = {};
          for (const [kc, aid] of kcToAction) {
            const t = actionTriggers(kc, keymap, keyIndexAt)[0];
            if (t) triggered[aid] = t;
          }
          setTriggeredByActionId(triggered);
        }
        if (!rkKeys) return;
        const map: Record<string, { keyIndex: number; layer: number }> = {};
        rkKeys.forEach((rk, idx) => {
          const aid = kcToAction.get(rk.keycode);
          if (aid && !map[aid]) {
            map[aid] = { keyIndex: idx, layer: rk.source_layer ?? 0 };
          }
        });
        setBoundByActionId(map);
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [mod.manifest.actions, previewTick, keys]);

  // Surface live runtime status errors published on `modules/<id>/status` (e.g. MQTT or Local Network failures)
  useEffect(() => {
    let alive = true;
    const shortId = mod.id.replace(/^widget-/, "");
    const topics = Array.from(new Set([`modules/${mod.id}/status`, `modules/${shortId}/status`]));
    const poll = () => {
      void Promise.all(topics.map((t) => v2Client.getBusRetained(t).catch(() => ({ messages: [] }))))
        .then((results) => {
          if (!alive) return;
          let found: string | null = null;
          for (const res of results) {
            const p = res.messages?.[0]?.payload as { last_error?: unknown; connected?: unknown } | undefined;
            if (p && typeof p.last_error === "string" && p.last_error.trim().length > 0 && p.connected !== true) {
              found = p.last_error.trim();
              break;
            }
          }
          setStatusError(found);
        })
        .catch(() => {});
    };
    poll();
    const id = window.setInterval(poll, 3000);
    return () => {
      alive = false;
      window.clearInterval(id);
    };
  }, [mod.id]);

  useEffect(() => {
    if (!showLogs) return;
    let alive = true;
    const poll = () => {
      void v2Client
        .getModuleDetail(mod.id)
        .then((r) => {
          if (!alive) return;
          setLogs(r.logs ?? []);
          setReadme(r.readme ?? null);
        })
        .catch(() => {});
    };
    poll();
    const id = window.setInterval(poll, 3000);
    return () => {
      alive = false;
      window.clearInterval(id);
    };
  }, [showLogs, mod.id]);

  // Settings whose `visible_when` rule doesn't match the current values stay hidden.
  const visibleSettings = mod.manifest.settings.filter((field) =>
    isSettingVisible(field, mod.manifest.settings, (key) => mod.state.config?.[key]),
  );

  const handleSettingChange = async (key: string, value: unknown) => {
    try {
      await v2Client.updateModuleState(mod.id, { config: { [key]: value } });
      await onUpdated();
      setPreviewTick((t) => t + 1);
      notify({ kind: "success", title: `Saved settings for ${mod.manifest.name}` });
    } catch (err) {
      notify({
        kind: "error",
        title: `Couldn’t save the settings for ${mod.manifest.name}.`,
        detail: toDaemonError(err).message,
      });
    }
  };

  const handleDisable = async () => {
    setBusyOp("disable");
    try {
      await v2Client.updateModuleState(mod.id, { enabled: false });
      await onUpdated();
    } catch (err) {
      notify({ kind: "error", title: `Couldn’t disable ${mod.manifest.name}.`, detail: toDaemonError(err).message });
    } finally {
      setBusyOp(null);
    }
  };

  const handleReload = async () => {
    setBusyOp("reload");
    try {
      await v2Client.reloadModule(mod.id);
      await onUpdated();
      setPreviewTick((t) => t + 1);
      notify({ kind: "success", title: `Reloaded ${mod.manifest.name}` });
    } catch (err) {
      notify({ kind: "error", title: `Couldn’t reload ${mod.manifest.name}.`, detail: toDaemonError(err).message });
    } finally {
      setBusyOp(null);
    }
  };

  // Same flow as Settings → Updates: inspect, review when what the module may do changes, then
  // install exactly what was inspected.
  const installUpdate = async (info: ModuleUpdateInfo, prepared: PreparedModuleUpdate) => {
    const version = await installModuleUpdate(info.source, prepared);
    setUpdateReview(null);
    setAvailUpdate(null);
    await onUpdated();
    notify({ kind: "success", title: `Updated ${mod.manifest.name} to v${version}` });
  };

  const handleUpdate = async () => {
    if (!availUpdate) return;
    const info = availUpdate;
    setBusyOp("update");
    try {
      const prepared = await prepareModuleUpdate(info);
      if (prepared.kind === "review") setUpdateReview(prepared);
      else await installUpdate(info, prepared);
    } catch (err) {
      notify({ kind: "error", title: `Couldn’t update ${mod.manifest.name}.`, detail: toDaemonError(err).message });
    } finally {
      setBusyOp(null);
    }
  };

  const handleApproveUpdate = async () => {
    if (!availUpdate || !updateReview) return;
    setBusyOp("update");
    try {
      await installUpdate(availUpdate, updateReview);
    } catch (err) {
      notify({ kind: "error", title: `Couldn’t update ${mod.manifest.name}.`, detail: toDaemonError(err).message });
    } finally {
      setBusyOp(null);
    }
  };

  const handleForkToLocal = async () => {
    const suggestedId = `${mod.id}-local`;
    const newId = window.prompt(
      `Fork "${mod.manifest.name}" to an editable local module.\n\nNew local module ID (lowercase letters, numbers, hyphens):`,
      suggestedId,
    );
    if (!newId?.trim()) return;
    setBusyOp("fork");
    try {
      await v2Client.forkModule({
        source_id: mod.id,
        new_id: newId.trim(),
        name: `${mod.manifest.name} (Local Fork)`,
      });
      await onUpdated();
      notify({ kind: "success", title: `Created an editable copy of ${mod.manifest.name}.` });
    } catch (err) {
      notify({
        kind: "error",
        title: `Couldn’t make a local copy of ${mod.manifest.name}.`,
        detail: toDaemonError(err).message,
      });
    } finally {
      setBusyOp(null);
    }
  };

  const handleUninstall = async () => {
    if (!window.confirm(`Uninstall "${mod.manifest.name}" (${mod.tier})? This deletes its folder from Keyglass.`)) {
      return;
    }
    setBusyOp("uninstall");
    try {
      await v2Client.uninstallModule(mod.id);
      await onUpdated();
      onUninstalled?.();
    } catch (err) {
      notify({ kind: "error", title: `Couldn’t remove ${mod.manifest.name}.`, detail: toDaemonError(err).message });
    } finally {
      setBusyOp(null);
    }
  };

  const handleTriggerAction = async (actionId: string) => {
    try {
      await v2Client.triggerAction(mod.id, actionId);
      setPreviewTick((t) => t + 1);
      notify({ kind: "success", title: `Triggered ${actionId}` });
    } catch (err) {
      notify({
        kind: "error",
        title: `Couldn’t run the ${mod.manifest.name} action.`,
        detail: toDaemonError(err).message,
      });
    }
  };

  const handleCopyDebugInfo = async () => {
    const subs = mod.manifest.channels?.subscribes ?? [];
    const pubs = mod.manifest.channels?.publishes ?? [];
    let currentLogs = logs;
    if (currentLogs.length === 0) {
      try {
        const res = await v2Client.getModuleLogs(mod.id);
        currentLogs = res.logs ?? [];
        setLogs(currentLogs);
      } catch {
        // best-effort log fetch for debug bundle
      }
    }
    const recentLogs = currentLogs
      .slice(-25)
      .map((l) => `[${l.level}] ${l.message}`)
      .join("\n");
    const report = [
      `### Keyglass Module Diagnostics`,
      `- **Module:** ${mod.manifest.name} (\`${mod.id}\`) v${mod.manifest.version} (${mod.tier})`,
      `- **Author:** ${mod.manifest.author || "Unknown"}${mod.manifest.license ? ` · License: ${mod.manifest.license}` : ""}`,
      `- **Healthy:** ${mod.healthy}${mod.last_error ? ` — \`${mod.last_error}\`` : ""}`,
      `- **Host Status:** ${JSON.stringify(mod.host_status ?? { state: "not_required" })}`,
      `- **Subscribes:** ${subs.join(", ") || "none"}`,
      `- **Publishes:** ${pubs.join(", ") || "none"}`,
      `- **Path:** \`${mod.path}\``,
      recentLogs ? `\n\`\`\`\n${recentLogs}\n\`\`\`` : "\n_(no recent logs)_",
    ].join("\n");
    try {
      await navigator.clipboard.writeText(report);
      notify({ kind: "success", title: "Copied diagnostic bundle to clipboard." });
    } catch {
      notify({ kind: "error", title: "Could not access clipboard." });
    }
  };

  const hs = mod.host_status;
  const canUninstall = mod.tier !== "bundled";
  const supportUrl = mod.manifest.support_url || mod.manifest.issues_url;

  return (
    <div className="kg-module-page">
      <div className="kg-page-header">
        <div className="kg-page-title-row">
          <h1>{mod.manifest.name}</h1>
          {mod.manifest.maturity && mod.manifest.maturity !== "stable" && (
            <span
              className="kg-pill-subtle"
              style={{
                color:
                  mod.manifest.maturity === "alpha"
                    ? "#fbbf24"
                    : mod.manifest.maturity === "beta"
                      ? "#a5b4fc"
                      : "#fca5a5",
                borderColor:
                  mod.manifest.maturity === "alpha"
                    ? "rgba(245,158,11,0.45)"
                    : mod.manifest.maturity === "beta"
                      ? "rgba(129,140,248,0.45)"
                      : "rgba(248,113,113,0.45)",
                textTransform: "capitalize",
              }}
            >
              {mod.manifest.maturity}
            </span>
          )}
          <span className="kg-pill-subtle">
            v{mod.manifest.version} · {mod.tier === "bundled" ? "Core" : mod.tier}
            {mod.manifest.forked_from ? ` (fork of ${mod.manifest.forked_from})` : ""}
          </span>
          {hs && hs.state !== "not_required" && (
            <span className={`kg-status-badge ${hs.state === "running" ? "is-ok" : "is-err"}`}>
              {hs.state === "running"
                ? `Host PID ${hs.pid}`
                : hs.state === "exited"
                  ? `Host Exited (${hs.code ?? "sig"})`
                  : "Host Error"}
            </span>
          )}
        </div>
        <div className="kg-header-actions">
          <button type="button" className="kg-btn-ghost" onClick={() => setShowPreview((v) => !v)}>
            {showPreview ? "Hide Preview ▴" : "Preview ▾"}
          </button>
          <button type="button" className="kg-btn-ghost" onClick={() => void handleReload()}>
            Reload
          </button>
          {mod.tier !== "local" && (
            <button
              type="button"
              className="kg-btn-ghost"
              disabled={busyOp !== null}
              onClick={() => void handleForkToLocal()}
              title="Copy into your local modules folder so you can customize its code"
            >
              {busyOp === "fork" ? "Forking…" : "Fork to Local"}
            </button>
          )}
          <button type="button" className="kg-btn-ghost" onClick={() => void handleDisable()}>
            Disable
          </button>
          {canUninstall && (
            <button
              type="button"
              className="kg-btn-ghost kg-btn-danger-ghost"
              disabled={busyOp === "uninstall"}
              onClick={() => void handleUninstall()}
            >
              Uninstall
            </button>
          )}
        </div>
      </div>

      {/* Deprecation / Move / Rename Banner */}
      {(mod.manifest.deprecated || mod.manifest.moved_to || availUpdate?.deprecated || availUpdate?.moved_to) && (
        <div className="kg-calm-card" style={{ marginTop: 0, borderColor: "rgba(251, 191, 36, 0.45)" }}>
          <div className="kg-calm-row">
            <div>
              <strong style={{ color: "#fbbf24" }}>
                {availUpdate?.moved_to || mod.manifest.moved_to
                  ? "This Module Has Moved / Been Replaced"
                  : "Deprecated Module"}
              </strong>
              <div className="kg-muted" style={{ fontSize: 12, marginTop: 4 }}>
                {availUpdate?.deprecation_message ||
                  mod.manifest.deprecation_message ||
                  "The author marked this module as deprecated."}
              </div>
              {(availUpdate?.moved_to || mod.manifest.moved_to) && (
                <div className="kg-muted" style={{ fontSize: 11, marginTop: 4 }}>
                  New location: <code>{availUpdate?.moved_to || mod.manifest.moved_to}</code>
                  {(availUpdate?.replaced_by || mod.manifest.replaced_by) && (
                    <>
                      {" "}
                      (new ID: <code>{availUpdate?.replaced_by || mod.manifest.replaced_by}</code>)
                    </>
                  )}
                </div>
              )}
            </div>
            {(availUpdate?.moved_to || mod.manifest.moved_to) && (
              <button
                type="button"
                className="kg-btn-primary"
                disabled={busyOp !== null}
                onClick={async () => {
                  const dest = availUpdate?.moved_to || mod.manifest.moved_to;
                  if (!dest) return;
                  setBusyOp("migrate");
                  try {
                    const insp = await v2Client.inspectModule(dest);
                    setMigrateReview({
                      dest,
                      inspectToken: insp.inspect_token,
                      disclosure: insp.preview.disclosure,
                      updateDiff: insp.preview.update_diff,
                    });
                  } catch (err) {
                    notify({
                      kind: "error",
                      title: `Couldn’t inspect replacement for ${mod.manifest.name}.`,
                      detail: toDaemonError(err).message,
                    });
                  } finally {
                    setBusyOp(null);
                  }
                }}
              >
                {busyOp === "migrate" ? "Inspecting…" : "Review & Migrate"}
              </button>
            )}
          </div>
        </div>
      )}

      {migrateReview && (
        <ModuleDisclosureReview
          title={`Review Migration → ${migrateReview.disclosure.name}`}
          disclosure={migrateReview.disclosure}
          diff={migrateReview.updateDiff}
          approveLabel="Approve & Migrate"
          busy={busyOp === "migrate"}
          onApprove={async () => {
            setBusyOp("migrate");
            try {
              const res = await v2Client.migrateModule(mod.id, migrateReview.dest, true, migrateReview.inspectToken);
              setMigrateReview(null);
              await onUpdated();
              notify({ kind: "success", title: `Migrated ${res.old_id} → ${res.new_id}!` });
            } catch (err) {
              notify({
                kind: "error",
                title: `Couldn’t replace ${mod.manifest.name}.`,
                detail: toDaemonError(err).message,
              });
            } finally {
              setBusyOp(null);
            }
          }}
          onCancel={() => setMigrateReview(null)}
        />
      )}

      {/* Update Banner — ONLY shown when an actual upstream update exists! */}
      {availUpdate?.has_update && !availUpdate.moved_to && updateReview && (
        <ModuleDisclosureReview
          title="Review Update"
          disclosure={updateReview.preview.disclosure}
          diff={updateReview.preview.update_diff}
          changelog={availUpdate.changelog}
          approveLabel="Approve & Update"
          busy={busyOp === "update"}
          onApprove={() => void handleApproveUpdate()}
          onCancel={() => setUpdateReview(null)}
        />
      )}
      {availUpdate?.has_update && !availUpdate.moved_to && !updateReview && (
        <div className="kg-calm-card kg-disclosure-box" style={{ marginTop: 0 }}>
          <div className="kg-calm-row">
            <div>
              <strong>{updateTitle(availUpdate)}</strong>
              <span className="kg-muted" style={{ fontSize: 11, marginLeft: 8 }}>
                via {availUpdate.list_name || "Direct Source"}
              </span>
              {availUpdate.changelog && (
                <div className="kg-muted" style={{ fontSize: 12, marginTop: 4 }}>
                  {availUpdate.changelog}
                </div>
              )}
              {availUpdate.host_changed && (
                <div style={{ fontSize: 11, color: "#fbbf24", marginTop: 4 }}>
                  Note: This update changes host-helper permissions; you will review changes before applying.
                </div>
              )}
            </div>
            <button
              type="button"
              className="kg-btn-primary"
              disabled={busyOp === "update"}
              onClick={() => void handleUpdate()}
            >
              {busyOp === "update" ? "Updating…" : "Update"}
            </button>
          </div>
        </div>
      )}

      <p className="kg-page-desc">{mod.manifest.description}</p>

      {/* Rich Module Metadata & Community Links */}
      <div
        className="kg-muted"
        style={{
          display: "flex",
          flexWrap: "wrap",
          gap: "4px 12px",
          fontSize: 11,
          alignItems: "center",
          marginTop: -8,
        }}
      >
        <span>
          By <strong>{mod.manifest.author || "Keyglass"}</strong>
        </span>
        {mod.manifest.license && <span>License: {mod.manifest.license}</span>}
        {mod.origin?.source && (
          <span>
            Source: <code>{mod.origin.source}</code>
          </span>
        )}
        {mod.tier === "local" && (
          <span>
            Local Path: <code>{mod.path}</code> (auto-reloads on edit)
          </span>
        )}
        {mod.manifest.homepage && (
          <a href={mod.manifest.homepage} target="_blank" rel="noreferrer" style={{ color: "#7dd3fc" }}>
            Homepage ↗
          </a>
        )}
        {mod.manifest.repository && (
          <a href={mod.manifest.repository} target="_blank" rel="noreferrer" style={{ color: "#7dd3fc" }}>
            Source ↗
          </a>
        )}
        {supportUrl && (
          <a href={supportUrl} target="_blank" rel="noreferrer" style={{ color: "#7dd3fc" }}>
            Support / Issues ↗
          </a>
        )}
        {mod.manifest.discord_url && (
          <a href={mod.manifest.discord_url} target="_blank" rel="noreferrer" style={{ color: "#a5b4fc" }}>
            Discord ↗
          </a>
        )}
        {mod.manifest.changelog_url && (
          <a href={mod.manifest.changelog_url} target="_blank" rel="noreferrer" style={{ color: "#7dd3fc" }}>
            Changelog ↗
          </a>
        )}
      </div>
      {mod.manifest.changelog && !availUpdate && (
        <div className="kg-muted" style={{ fontSize: 11, marginTop: -4 }}>
          Release notes (v{mod.manifest.version}): {mod.manifest.changelog}
        </div>
      )}

      {!mod.healthy && mod.last_error && (
        <div className="kg-error-banner">
          <strong>Module Error:</strong> {mod.last_error}
        </div>
      )}

      {statusError && (
        <div className="kg-error-banner">
          <strong>Connection / Runtime Notice:</strong> {statusError}
        </div>
      )}

      {showPreview && (
        <div className="kg-surface-wrap kg-surface-compact">
          <KeyboardSurface keys={keys} selectedKey={null} showLivePreview previewTick={previewTick} />
        </div>
      )}

      {mod.manifest.ui?.builtin_view === "binding-import" && (
        <BindingImportPanel key={mod.id} moduleId={mod.id} moduleSnapshot={mod} />
      )}

      {/* Clean Settings Card */}
      <div className="kg-calm-card kg-settings-stack">
        {mod.manifest.settings.length > 0 && (
          <div
            className="kg-calm-row"
            style={{ paddingBottom: 8, marginBottom: 4, borderBottom: "1px solid rgba(255,255,255,0.06)" }}
          >
            <span className="kg-muted" style={{ fontSize: 11 }}>
              Editing: <strong style={{ color: "rgba(255,255,255,0.85)" }}>Shared (Default)</strong> — applies across
              computers unless overridden by an OS, computer, or app profile.
            </span>
          </div>
        )}
        {mod.manifest.settings.length === 0 ? (
          <div className="kg-muted">This module has no configurable settings.</div>
        ) : (
          visibleSettings.map((field) => {
            const fieldSrc = activeProfile?.field_sources?.[`${mod.id}.${field.key}`];
            const shadowedBy = fieldSrc && fieldSrc.profile_id !== "default" ? fieldSrc : null;
            return (
              <div key={field.key} className={`kg-setting-row${field.kind === "list" ? " is-stacked" : ""}`}>
                <div className="kg-setting-meta">
                  {field.kind !== "list" ? (
                    <label className="kg-setting-label" htmlFor={`module-setting-${field.key}`}>
                      {field.label}
                    </label>
                  ) : (
                    <div className="kg-setting-label">{field.label}</div>
                  )}
                  {field.description && <div className="kg-muted">{field.description}</div>}
                  {shadowedBy && (
                    <div style={{ marginTop: 4, display: "flex", alignItems: "center", gap: 8, fontSize: 11 }}>
                      <span style={{ color: "#7dd3fc" }}>
                        Active value overridden by <strong>{shadowedBy.profile_name}</strong>
                      </span>
                      {onOpenProfile && (
                        <button
                          type="button"
                          className="kg-btn-ghost"
                          style={{ padding: "1px 7px", fontSize: 11 }}
                          onClick={() => onOpenProfile(shadowedBy.profile_id)}
                        >
                          Edit in {shadowedBy.profile_name} →
                        </button>
                      )}
                    </div>
                  )}
                </div>
                {field.kind !== "list" && (
                  <div className="kg-setting-ctrl">
                    <SettingControl
                      field={field}
                      id={`module-setting-${field.key}`}
                      value={mod.state.config?.[field.key]}
                      onChange={(v) => void handleSettingChange(field.key, v)}
                      mediaFiles={mediaFiles}
                      pickFile={pickFile}
                    />
                  </div>
                )}
                {field.kind === "list" && (
                  <ListSettingEditor
                    key={`${mod.id}:${field.key}`}
                    field={field}
                    value={mod.state.config?.[field.key]}
                    onChange={(rows) => void handleSettingChange(field.key, rows)}
                    mediaFiles={mediaFiles}
                    pickFile={pickFile}
                  />
                )}
              </div>
            );
          })
        )}
      </div>

      {/* Advertised Keymap Actions with LIVE Bound / Unassigned Status */}
      {(mod.manifest.actions ?? []).length > 0 && (
        <div className="kg-calm-card">
          <div className="kg-section-head">
            <div>
              <div className="kg-row-title">Advertised Keymap Actions</div>
              <div className="kg-muted">Bind any of these actions to a physical key in the Keymap.</div>
            </div>
            <button type="button" className="kg-btn-ghost" onClick={() => onOpenKeymap()}>
              Open Keymap →
            </button>
          </div>
          <div className="kg-actions-list">
            {(mod.manifest.actions ?? []).map((a) => {
              const fullId = `${mod.id}.${a.id}`;
              const bound = boundByActionId[fullId] ?? boundByActionId[`${mod.id}:${a.id}`];
              const triggered = bound ? undefined : triggeredByActionId[fullId];
              return (
                <div key={a.id} className="kg-action-row">
                  <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                    <strong>{a.label}</strong>
                    {bound ? (
                      <button
                        type="button"
                        className="kg-status-badge is-ok"
                        style={{ border: "none", cursor: "pointer" }}
                        onClick={() => onOpenKeymap(bound.keyIndex)}
                        title="Click to edit this key in the Keymap"
                      >
                        Bound · Key {bound.keyIndex} (L{bound.layer})
                      </button>
                    ) : triggered ? (
                      <button
                        type="button"
                        className="kg-status-badge is-ok"
                        style={{ border: "none", cursor: triggered.keyIndex != null ? "pointer" : "default" }}
                        onClick={() => triggered.keyIndex != null && onOpenKeymap(triggered.keyIndex)}
                        title="Click to edit this key in the Keymap"
                      >
                        Bound · {triggered.words}
                      </button>
                    ) : (
                      <span className="kg-status-badge is-warn">Unassigned</span>
                    )}
                  </div>
                  <div style={{ display: "flex", gap: 6 }}>
                    <button type="button" className="kg-btn-ghost" onClick={() => void handleTriggerAction(a.id)}>
                      Test
                    </button>
                    {!bound && !triggered && (
                      <button
                        type="button"
                        className="kg-btn-ghost"
                        aria-label={`Bind ${a.label} →`}
                        onClick={() => (onBindAction ? onBindAction(fullId) : onOpenKeymap())}
                      >
                        Bind →
                      </button>
                    )}
                  </div>
                </div>
              );
            })}
          </div>
        </div>
      )}

      {/* Quiet Collapsible Troubleshooting, Wiring & Support */}
      <div className="kg-footer-tools">
        <button type="button" className="kg-btn-ghost" onClick={() => setShowLogs((v) => !v)}>
          {showLogs ? "Hide Logs, Info & Support ▴" : "Logs, Info & Support ▾"}
        </button>
        <button type="button" className="kg-btn-ghost" onClick={() => void handleCopyDebugInfo()}>
          Copy Debug Info
        </button>
      </div>

      {showLogs && (
        <div className="kg-calm-card kg-logs-box" style={{ display: "flex", flexDirection: "column", gap: 12 }}>
          <div style={{ display: "grid", gridTemplateColumns: "repeat(auto-fit, minmax(220px, 1fr))", gap: 10 }}>
            <div>
              <div className="kg-group-label">Module Info</div>
              <div className="kg-muted" style={{ marginTop: 4 }}>
                Author: <strong>{mod.manifest.author || "Community"}</strong>
                {mod.manifest.license ? ` · ${mod.manifest.license}` : ""}
              </div>
              <div className="kg-muted" style={{ marginTop: 2, wordBreak: "break-all" }}>
                Folder: <code>{mod.path}</code>
              </div>
              {(mod.manifest.homepage || mod.manifest.repository || mod.manifest.issues_url) && (
                <div style={{ display: "flex", gap: 10, marginTop: 6, fontSize: 12 }}>
                  {mod.manifest.homepage && (
                    <a href={mod.manifest.homepage} target="_blank" rel="noreferrer" style={{ color: "#93c5fd" }}>
                      Homepage ↗
                    </a>
                  )}
                  {mod.manifest.repository && (
                    <a href={mod.manifest.repository} target="_blank" rel="noreferrer" style={{ color: "#93c5fd" }}>
                      Source ↗
                    </a>
                  )}
                  {mod.manifest.issues_url && (
                    <a href={mod.manifest.issues_url} target="_blank" rel="noreferrer" style={{ color: "#93c5fd" }}>
                      Report Issue ↗
                    </a>
                  )}
                </div>
              )}
            </div>
            <div>
              <div className="kg-group-label">Bus Wiring (Who Talks to Whom)</div>
              <div className="kg-muted" style={{ marginTop: 4 }}>
                <strong>Subscribes:</strong> {(mod.manifest.channels?.subscribes ?? []).join(", ") || "none"}
              </div>
              <div className="kg-muted" style={{ marginTop: 2 }}>
                <strong>Publishes:</strong> {(mod.manifest.channels?.publishes ?? []).join(", ") || "none"}
              </div>
              {(mod.manifest.provides ?? []).length > 0 && (
                <div className="kg-muted" style={{ marginTop: 2 }}>
                  <strong>Provides role:</strong> {(mod.manifest.provides ?? []).join(", ")}
                </div>
              )}
            </div>
          </div>

          {readme && (
            <div>
              <div className="kg-group-label">README</div>
              <pre className="kg-logs-pre" style={{ marginTop: 4, maxHeight: 160 }}>
                {readme}
              </pre>
            </div>
          )}

          <div>
            <div className="kg-group-label">Recent Logs</div>
            {logs.length === 0 ? (
              <div className="kg-muted" style={{ marginTop: 4 }}>
                No recent logs.
              </div>
            ) : (
              <pre className="kg-logs-pre" style={{ marginTop: 4 }}>
                {logs
                  .slice(-30)
                  .map((l) => `[${l.level}] ${l.message}`)
                  .join("\n")}
              </pre>
            )}
          </div>
        </div>
      )}
    </div>
  );
};
