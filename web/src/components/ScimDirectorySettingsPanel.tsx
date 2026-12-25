/**
 * SCIM directory admin panel — mounted inside `OperationsPage`.
 *
 * Admins attach one WorkOS Directory id per org with a default role
 * (viewer / editor / admin) and a directory type label. SCIM-
 * provisioned users get a role DERIVED from their IdP group
 * memberships: the highest-ranked group→role mapping among the groups
 * they belong to, falling back to the directory `defaultRole` when no
 * group is mapped. The "Group → role mappings" section below the
 * directory form is where the admin configures those mappings (a synced
 * group is picked by name, not by raw id).
 *
 * Admin-only. Calls `bumpPlatformVersion(SCIM_MUTATION_TAGS)` after a successful
 * attach / revoke / mapping change so other panels that depend on
 * membership counts refetch.
 *
 * Used by `OperationsPage.tsx`.
 */

import React, { useEffect, useState } from "react";
import { ClipboardList, Link2, Plus, RefreshCw, Save, Trash2 } from "lucide-react";

import { api } from "../api";
import { useWorkflowStore } from "../store";
import { getResolvedLocale, useT } from "../i18n";
import { useConfirm } from "./ConfirmDialog";
import { Button } from '@/components/ui/Button'
import { FormField, SelectControl } from '@/components/ui/Form'
import { PLATFORM_TAG, useInvalidationNonce } from '../lib/query-cache'

const SCIM_MUTATION_TAGS = ['scim', 'members', 'roles'] as const

const SCIM_TAGS = [PLATFORM_TAG, 'scim', 'roles'] as const

type DefaultRole = "viewer" | "editor" | "admin";
type DirectoryStatus = "active" | "revoked";

type ScimDirectoryRow = {
  id: string;
  orgId: string;
  providerDirectoryId: string;
  directoryType: string | null;
  defaultRole: DefaultRole;
  status: DirectoryStatus;
  lastSyncedAt: string | null;
  createdAt: string | null;
};

/** One synced IdP group, as returned by `GET /org/scim/groups`. The
 *  picker shows `name`; `providerGroupId` is the stable id the mapping
 *  is keyed on. */
type ScimGroupRow = {
  id: string;
  providerGroupId: string;
  name: string;
};

/** One configured group→role mapping, as returned by
 *  `GET /org/scim/group-role-mappings`. `role` is one of the three
 *  built-ins (custom-role mapping is not supported yet). */
type ScimGroupRoleMappingRow = {
  id: string;
  scimDirectoryId: string;
  providerGroupId: string;
  groupName: string | null;
  role: string;
};

const EMPTY_FORM: { providerDirectoryId: string; directoryType: string; defaultRole: DefaultRole } = {
  providerDirectoryId: "",
  directoryType: "",
  defaultRole: "viewer",
};

const ROLES: readonly DefaultRole[] = ["viewer", "editor", "admin"];

export function ScimDirectorySettingsPanel({
  canConfigureDirectory = true,
  canSetRoles = true,
}: {
  canConfigureDirectory?: boolean;
  canSetRoles?: boolean;
} = {}) {
  const { t } = useT();
  const confirmDialog = useConfirm();
  const bumpPlatformVersion = useWorkflowStore((state) => state.bumpPlatformVersion);
  const addToast = useWorkflowStore((state) => state.addToast);
  const platformVersion = useInvalidationNonce(SCIM_TAGS)

  const [directories, setDirectories] = useState<ScimDirectoryRow[] | null>(null);
  const [mappings, setMappings] = useState<ScimGroupRoleMappingRow[]>([]);
  const [groups, setGroups] = useState<ScimGroupRow[]>([]);
  const [groupsCapped, setGroupsCapped] = useState(false);
  // A failed mapping or group read must not look like an empty answer.
  const [incomplete, setIncomplete] = useState(false);
  const [form, setForm] = useState(EMPTY_FORM);
  const [mappingForm, setMappingForm] = useState<{ providerGroupId: string; role: DefaultRole }>({
    providerGroupId: "",
    role: "viewer",
  });
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [addingMapping, setAddingMapping] = useState(false);
  const [resyncing, setResyncing] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError(null);
    // Directories drive the panel's loading/error state; a failed mapping or
    // group read only marks the mappings section.
    Promise.all([
      api("/org/scim/directories") as Promise<{ directories: ScimDirectoryRow[] }>,
      (api("/org/scim/group-role-mappings") as Promise<{ mappings: ScimGroupRoleMappingRow[] }>).catch(() => null),
      (api("/org/scim/groups?limit=200") as Promise<{ groups: ScimGroupRow[]; capped: boolean }>).catch(() => null),
    ])
      .then(([dirs, maps, grps]) => {
        if (cancelled) return;
        setDirectories(dirs.directories);
        setMappings(maps?.mappings ?? []);
        setGroups(grps?.groups ?? []);
        setGroupsCapped(!!grps?.capped);
        setIncomplete(!maps?.mappings || !grps?.groups);
      })
      .catch((err) => {
        if (cancelled) return;
        setDirectories(null);
        setError(err instanceof Error ? err.message : (t("scim.errorLoad")));
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [platformVersion, t]);

  const activeDirectory = directories?.find((d) => d.status === "active");

  const mappedGroupIds = new Set(mappings.map((m) => m.providerGroupId));
  const unmappedGroups = groups.filter((g) => !mappedGroupIds.has(g.providerGroupId));
  const groupName = (row: ScimGroupRoleMappingRow) => row.groupName ?? row.providerGroupId;

  const attach = async (event: React.FormEvent) => {
    event.preventDefault();
    const providerDirectoryId = form.providerDirectoryId.trim();
    if (!providerDirectoryId) {
      setError(t("scim.errorMissing"));
      return;
    }
    setSaving(true);
    setError(null);
    try {
      await api("/org/scim/directories", {
        method: "POST",
        body: JSON.stringify({
          providerDirectoryId,
          directoryType: form.directoryType.trim() || undefined,
          defaultRole: form.defaultRole,
        }),
      });
      addToast(t("scim.toast.attached"), "success");
      setForm(EMPTY_FORM);
      bumpPlatformVersion(SCIM_MUTATION_TAGS);
    } catch (err) {
      setError(err instanceof Error ? err.message : (t("scim.errorAttach")));
    } finally {
      setSaving(false);
    }
  };

  const revoke = async (row: ScimDirectoryRow) => {
    if (!(await confirmDialog({ body: t("scim.disconnectPrompt", { id: row.providerDirectoryId }), tone: "danger" }))) {
      return;
    }
    try {
      await api(`/org/scim/directories/${row.id}`, { method: "DELETE" });
      addToast(t("scim.toast.disconnected"), "success");
      bumpPlatformVersion(SCIM_MUTATION_TAGS);
    } catch (err) {
      addToast(err instanceof Error ? err.message : (t("scim.errorDisconnect")), "error");
    }
  };

  const addMapping = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!mappingForm.providerGroupId) return;
    setAddingMapping(true);
    try {
      await api("/org/scim/group-role-mappings", {
        method: "POST",
        body: JSON.stringify({ providerGroupId: mappingForm.providerGroupId, role: mappingForm.role }),
      });
      addToast(t("scim.mappings.toast.added"), "success");
      setMappingForm({ providerGroupId: "", role: "viewer" });
      bumpPlatformVersion(SCIM_MUTATION_TAGS);
    } catch (err) {
      addToast(err instanceof Error ? err.message : (t("scim.mappings.errorAdd")), "error");
    } finally {
      setAddingMapping(false);
    }
  };

  const updateMappingRole = async (row: ScimGroupRoleMappingRow, role: DefaultRole) => {
    if (role === row.role) return;
    const previousRole = row.role;
    // Optimistically reflect the new role so the controlled <select> doesn't
    // snap back to the old value while the POST + refetch are in flight (the
    // select's `value` is bound to `mappings`). Revert on failure.
    setMappings((current) => current.map((m) => (m.id === row.id ? { ...m, role } : m)));
    try {
      await api(`/org/scim/group-role-mappings/${row.id}`, {
        method: "POST",
        body: JSON.stringify({ role }),
      });
      addToast(t("scim.mappings.toast.updated"), "success");
      bumpPlatformVersion(SCIM_MUTATION_TAGS);
    } catch (err) {
      setMappings((current) => current.map((m) => (m.id === row.id ? { ...m, role: previousRole } : m)));
      addToast(err instanceof Error ? err.message : (t("scim.mappings.errorUpdate")), "error");
    }
  };

  const removeMapping = async (row: ScimGroupRoleMappingRow) => {
    if (!(await confirmDialog({ body: t("scim.mappings.removePrompt", { group: groupName(row) }), tone: "danger" }))) {
      return;
    }
    try {
      await api(`/org/scim/group-role-mappings/${row.id}`, { method: "DELETE" });
      addToast(t("scim.mappings.toast.removed"), "success");
      bumpPlatformVersion(SCIM_MUTATION_TAGS);
    } catch (err) {
      addToast(err instanceof Error ? err.message : (t("scim.mappings.errorRemove")), "error");
    }
  };

  const resyncRoles = async () => {
    setResyncing(true);
    try {
      const result = (await api("/org/scim/resync", { method: "POST" })) as {
        membersResynced?: number;
        membersChanged?: number;
      };
      addToast(
        // Keep the collection total distinct from the row index.
        // for pluralization, which would route to `_one`/`_other` keys.
        t("scim.mappings.resync.toast", {
          members: result?.membersResynced ?? 0,
          changed: result?.membersChanged ?? 0,
        }),
        "success",
      );
      bumpPlatformVersion(SCIM_MUTATION_TAGS);
    } catch (err) {
      addToast(err instanceof Error ? err.message : (t("scim.mappings.resync.error")), "error");
    } finally {
      setResyncing(false);
    }
  };

  return (
    <section className="we-budget-settings" aria-labelledby="scim-heading">
      <header className="we-budget-settings__header">
        <ClipboardList size={18} aria-hidden="true" />
        <h3 id="scim-heading">{t("scim.heading")}</h3>
      </header>

      {loading ? (
        <p className="we-budget-settings__status">{t("scim.loading")}</p>
      ) : !directories ? (
        <div className="we-budget-settings__error" role="alert">{error ?? t("scim.errorLoad")}</div>
      ) : (
        <>
          {directories.length > 0 && (
            <table className="we-table we-table--compact" aria-label={t("scim.list.aria")}>
              <thead>
                <tr>
                  <th>{t("scim.col.directoryId")}</th>
                  <th>{t("scim.col.type")}</th>
                  <th>{t("scim.col.defaultRole")}</th>
                  <th>{t("scim.col.status")}</th>
                  <th>{t("scim.col.lastSynced")}</th>
                  <th aria-label={t("scim.col.actions")} />
                </tr>
              </thead>
              <tbody>
                {directories.map((row) => (
                  <tr key={row.id}>
                    <td><code>{row.providerDirectoryId}</code></td>
                    <td>{row.directoryType || "—"}</td>
                    <td>{row.defaultRole}</td>
                    <td>{row.status}</td>
                    <td>{row.lastSyncedAt ? new Date(row.lastSyncedAt).toLocaleString(getResolvedLocale()) : "—"}</td>
                    <td>
                      {canConfigureDirectory && row.status === "active" && (
                        <Button variant="ghost"
                          type="button"

                          onClick={() => revoke(row)}
                          aria-label={t("scim.disconnectAria", { id: row.providerDirectoryId })}
                        >
                          <Trash2 size={14} aria-hidden="true" /> {t("scim.disconnect")}
                        </Button>
                      )}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}

          {canConfigureDirectory && !activeDirectory && (
            <form className="we-budget-settings__form" onSubmit={attach} noValidate>
              <FormField
                label={t("scim.field.directoryId")}
                hint={t("scim.field.directoryIdHint")}
                required
              >
                {(controlProps) => (
                  <input
                    {...controlProps}
                    type="text"
                    placeholder={t("scim.field.directoryIdPlaceholder")}
                    value={form.providerDirectoryId}
                    onChange={(e) => setForm({ ...form, providerDirectoryId: e.target.value })}
                  />
                )}
              </FormField>

              <FormField label={t("scim.field.type")}>
                {(controlProps) => (
                  <input
                    {...controlProps}
                    type="text"
                    placeholder={t("scim.field.typePlaceholder")}
                    value={form.directoryType}
                    onChange={(e) => setForm({ ...form, directoryType: e.target.value })}
                  />
                )}
              </FormField>

              <FormField
                label={t("scim.field.defaultRole")}
                hint={t("scim.field.defaultRoleHint")}
              >
                {(controlProps) => (
                  <select
                    {...controlProps}
                    value={form.defaultRole}
                    onChange={(e) => setForm({ ...form, defaultRole: e.target.value as DefaultRole })}
                  >
                    <option value="viewer">{t("scim.role.viewer")}</option>
                    <option value="editor">{t("scim.role.editor")}</option>
                    <option value="admin">{t("scim.role.admin")}</option>
                  </select>
                )}
              </FormField>

              {error && (
                <div className="we-budget-settings__error" role="alert">
                  {error}
                </div>
              )}

              <Button variant="primary"
                type="submit"
                className="we-budget-settings__save"
                disabled={saving || form.providerDirectoryId.trim().length === 0}
              >
                {saving ? <>{t("scim.connecting")}</> : <><Link2 size={14} aria-hidden="true" /> {t("scim.connect")}</>}
                {!saving && <Save size={14} aria-hidden="true" />}
              </Button>
            </form>
          )}

          {activeDirectory && (
            <section className="we-scim-mappings" aria-labelledby="scim-mappings-heading">
              <header className="we-budget-settings__header">
                <h4 id="scim-mappings-heading">{t("scim.mappings.heading")}</h4>
                {canSetRoles && mappings.length > 0 && (
                  <Button variant="ghost"
                    type="button"

                    onClick={resyncRoles}
                    disabled={resyncing}
                    aria-label={t("scim.mappings.resync.aria")}
                  >
                    <RefreshCw size={14} aria-hidden="true" />{" "}
                    {resyncing ? t("scim.mappings.resync.running") : t("scim.mappings.resync.button")}
                  </Button>
                )}
              </header>
              <p className="helper-text">{t("scim.mappings.intro")}</p>
              {mappings.length > 0 && (
                <p className="helper-text">{t("scim.mappings.resync.hint")}</p>
              )}

              {mappings.length > 0 ? (
                <table className="we-table we-table--compact" aria-label={t("scim.mappings.list.aria")}>
                  <thead>
                    <tr>
                      <th>{t("scim.mappings.col.group")}</th>
                      <th>{t("scim.mappings.col.role")}</th>
                      <th aria-label={t("scim.mappings.col.actions")} />
                    </tr>
                  </thead>
                  <tbody>
                    {mappings.map((row) => (
                      <tr key={row.id}>
                        <td>{groupName(row)}</td>
                        <td>
                          <SelectControl
                            value={row.role}
                            disabled={!canSetRoles}
                            aria-label={t("scim.mappings.roleAria", { group: groupName(row) })}
                            onChange={(e) => updateMappingRole(row, e.target.value as DefaultRole)}
                          >
                            {ROLES.map((r) => (
                              <option key={r} value={r}>{t(`scim.role.${r}`)}</option>
                            ))}
                          </SelectControl>
                        </td>
                        <td>
                          {canSetRoles && (
                            <Button variant="ghost"
                              type="button"

                              onClick={() => removeMapping(row)}
                              aria-label={t("scim.mappings.removeAria", { group: groupName(row) })}
                            >
                              <Trash2 size={14} aria-hidden="true" /> {t("scim.mappings.remove")}
                            </Button>
                          )}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              ) : !incomplete && (
                <p className="we-budget-settings__status">
                  {t(groups.length === 0 ? "scim.mappings.emptyNoGroups" : "scim.mappings.emptyNoMappings")}
                </p>
              )}
              {incomplete && (
                <div className="we-budget-settings__error" role="alert">{t("scim.mappings.errorLoad")}</div>
              )}

              {canSetRoles && groupsCapped && (
                <p className="we-budget-settings__status">{t("scim.mappings.capped", { count: groups.length })}</p>
              )}
              {canSetRoles && !incomplete && groups.length > 0 && (
                unmappedGroups.length > 0 ? (
                  <form className="we-budget-settings__form" onSubmit={addMapping} noValidate>
                    <FormField label={t("scim.mappings.add.group")} required>
                      {(controlProps) => (
                        <select
                          {...controlProps}
                          value={mappingForm.providerGroupId}
                          onChange={(e) => setMappingForm({ ...mappingForm, providerGroupId: e.target.value })}
                        >
                          <option value="">{t("scim.mappings.add.groupPlaceholder")}</option>
                          {unmappedGroups.map((g) => (
                            <option key={g.providerGroupId} value={g.providerGroupId}>{g.name}</option>
                          ))}
                        </select>
                      )}
                    </FormField>

                    <FormField label={t("scim.mappings.add.role")}>
                      {(controlProps) => (
                        <select
                          {...controlProps}
                          value={mappingForm.role}
                          onChange={(e) => setMappingForm({ ...mappingForm, role: e.target.value as DefaultRole })}
                        >
                          {ROLES.map((r) => (
                            <option key={r} value={r}>{t(`scim.role.${r}`)}</option>
                          ))}
                        </select>
                      )}
                    </FormField>

                    <Button variant="primary"
                      type="submit"
                      className="we-budget-settings__save"
                      disabled={addingMapping || !mappingForm.providerGroupId}
                    >
                      {addingMapping
                        ? <>{t("scim.mappings.add.adding")}</>
                        : <><Plus size={14} aria-hidden="true" /> {t("scim.mappings.add.submit")}</>}
                    </Button>
                  </form>
                ) : !groupsCapped && (
                  <p className="we-budget-settings__status">{t("scim.mappings.allMapped")}</p>
                )
              )}
            </section>
          )}
        </>
      )}
    </section>
  );
}
