/** Saved workflow inventory controller with server-backed filtering and optimistic organization. */

import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { WorkflowsDashboardView } from './WorkflowsDashboardView'
import {
  UNGROUPED_FOLDER,
  sortFlows,
  updateCollapsedFolders,
} from './workflows-dashboard-model'
import { api, contractApi } from '../api'
import { isPostWorkflowsIdPauseResponse } from '../lib/api-guards/operations/PostWorkflowsIdPause'
import { useWorkflowStore } from '../store'
import type { SavedWorkflow } from '../types'
import { getResolvedLocale, tApiError, useT } from '../i18n'
import { DEFAULT_FLOWS_SORT, nextFlowsSort, readFlowsFilters, writeFlowsFilters, type FlowsSort, type SortKey } from '../flows-filters'
import {
  activeTextSearch,
  classifyTextSearch,
  TEXT_SEARCH_MAX_CHARACTERS,
  TEXT_SEARCH_MIN_INDEXABLE_CHARACTERS,
} from '../lib/text-search'
import { orgConfigValue } from '../lib/org-config-model'
import { PLATFORM_TAG, useInvalidationNonce } from '../lib/query-cache'

const WORKFLOW_MUTATION_TAGS = ['workflows'] as const

const WORKFLOW_DASHBOARD_TAGS = [PLATFORM_TAG, 'workflows', 'org-config', 'runs'] as const

const STATUS_PAUSED_CIRCUIT_BREAKER = 'paused_circuit_breaker'
const STATUS_PAUSED_MANUAL = 'paused_manual'
const STATUS_PAUSED_UPSTREAM = 'paused_upstream_degraded'

const PAGE_SIZE = 100

const NO_HEALTH_SCORES: Readonly<Record<string, number>> = {}

const UNGROUPED = UNGROUPED_FOLDER

const DEFAULT_RETENTION_DAYS = 30

type FolderGroup = { key: string; items: SavedWorkflow[] }

const countLabel = (count: number | null, more: boolean) => (count === null ? '' : `${count}${more ? '+' : ''}`)

export type WorkflowCreationMode = 'describe' | 'blank' | 'template'
export type WorkflowsDashboardProps = {
  onOpen: (id: string) => void
  onCreate?: (mode: WorkflowCreationMode) => void
  canWrite?: boolean
}
function useWorkflowsDashboardController({
  onOpen,
  onCreate,
  canWrite = true,
}: WorkflowsDashboardProps) {
  const { t } = useT()
  const addToast = useWorkflowStore(state => state.addToast)
  const platformVersion = useInvalidationNonce(WORKFLOW_DASHBOARD_TAGS)
  const bumpPlatformVersion = useWorkflowStore(state => state.bumpPlatformVersion)
  const [workflows, setWorkflows] = useState<SavedWorkflow[]>([])
  // Callbacks read the latest list through a ref, so an optimistic edit
  // (which replaces `workflows`) does not recreate every handler and the
  // controller model along with it. (Guarded ref write during render: idempotent.)
  const workflowsRef = useRef(workflows)
  workflowsRef.current = workflows
  const [loading, setLoading] = useState(false)
  const [loadError, setLoadError] = useState<string | null>(null)
  const recoveryBusyRef = useRef(new Set<string>())
  const [recoveryBusyIds, setRecoveryBusyIds] = useState<Set<string>>(() => new Set())
  const [hasMore, setHasMore] = useState(false)
  const [loadingMore, setLoadingMore] = useState(false)
  const [draggingId, setDraggingId] = useState<string | null>(null)
  const [dropTarget, setDropTarget] = useState<string | null>(null)
  const [newFolderHover, setNewFolderHover] = useState(false)
  const [newFolderDropFor, setNewFolderDropFor] = useState<string | null>(null)
  const [newFolderDraft, setNewFolderDraft] = useState('')
  const [query, setQuery] = useState(() => readFlowsFilters()?.query ?? '')
  const [debouncedQuery, setDebouncedQuery] = useState(() => activeTextSearch(readFlowsFilters()?.query ?? ''))
  const [sort, setSort] = useState<FlowsSort>(() => readFlowsFilters()?.sort ?? DEFAULT_FLOWS_SORT)
  const toggleSort = useCallback((key: SortKey) => setSort((current) => nextFlowsSort(current, key)), [])
  const [healthScores, setHealthScores] = useState<Readonly<Record<string, number>>>({})
  const reportHealthScore = useCallback((workflowId: string, score: number) => {
    setHealthScores((current) => (current[workflowId] === score ? current : { ...current, [workflowId]: score }))
  }, [])
  const [tagFilters, setTagFilters] = useState<string[]>(() => readFlowsFilters()?.tags ?? [])
  const [tagOptions, setTagOptions] = useState<string[]>([])
  const [folderFilter, setFolderFilter] = useState(() => readFlowsFilters()?.folder ?? '')
  const [folderOptions, setFolderOptions] = useState<string[]>([])
  const [collapsedFolders, setCollapsedFolders] = useState<string[]>(
    () => readFlowsFilters()?.collapsedFolders ?? [],
  )
  const collapsedFoldersRef = useRef(collapsedFolders)
  const [renamingFolder, setRenamingFolder] = useState<string | null>(null)
  const [renameDraft, setRenameDraft] = useState('')
  const [confirmDeleteFolder, setConfirmDeleteFolder] = useState<string | null>(null)
  const [renamingTag, setRenamingTag] = useState(false)
  const [tagRenameDraft, setTagRenameDraft] = useState('')
  const [confirmDeleteTag, setConfirmDeleteTag] = useState(false)
  const [selectionMode, setSelectionMode] = useState(false)
  const [selectedIds, setSelectedIds] = useState<Set<string>>(() => new Set())
  const [bulkFolderDraft, setBulkFolderDraft] = useState('')
  const [bulkTagDraft, setBulkTagDraft] = useState('')
  const [showTrashed, setShowTrashed] = useState(false)
  // The open view counts its loaded rows; this is the size of the other one.
  const [otherViewCount, setOtherViewCount] = useState<number | null>(null)
  const [retentionDays, setRetentionDays] = useState<number | null>(null)
  const [trashNowMs, setTrashNowMs] = useState<number | null>(null)
  const listRequestSeq = useRef(0)
  const queryState = useMemo(() => classifyTextSearch(query), [query])
  const searchHint = queryState.kind === 'too-short'
    ? t('apiErrors.search_query_too_short', { minChars: TEXT_SEARCH_MIN_INDEXABLE_CHARACTERS })
    : queryState.kind === 'too-long'
      ? t('apiErrors.search_query_too_long', { maxChars: TEXT_SEARCH_MAX_CHARACTERS })
      : queryState.kind === 'invalid-characters'
        ? t('apiErrors.search_query_invalid_characters')
        : null
  const searchInvalid = queryState.kind === 'too-long' || queryState.kind === 'invalid-characters'
  const buildListParams = useCallback(() => {
    const params = new URLSearchParams()
    tagFilters.forEach(tag => params.append('tag', tag))
    if (folderFilter) params.set('folder', folderFilter)
    if (debouncedQuery) params.set('q', debouncedQuery)
    return params
  }, [tagFilters, folderFilter, debouncedQuery])
  const load = useCallback(async () => {
    const requestSeq = listRequestSeq.current + 1
    listRequestSeq.current = requestSeq
    setLoading(true)
    setLoadError(null)
    try {
      const qs = showTrashed ? '' : buildListParams().toString()
      const base = showTrashed ? '/workflows/trash' : '/workflows'
      const data = await api(`${base}${qs ? `?${qs}` : ''}`)
      if (listRequestSeq.current !== requestSeq) return
      const page = Array.isArray(data) ? (data as SavedWorkflow[]) : []
      setWorkflows(page)
      setHasMore(page.length === PAGE_SIZE)
    } catch (error) {
      if (listRequestSeq.current !== requestSeq) return
      const message = error instanceof Error ? error.message : t('workflowsDashboard.toastFailed')
      setLoadError(message)
      addToast(message, 'error')
    } finally {
      if (listRequestSeq.current === requestSeq) setLoading(false)
    }
  }, [addToast, t, buildListParams, showTrashed])
  const loadMore = useCallback(async () => {
    if (loadingMore) return
    const oldest = workflows[workflows.length - 1]
    const cursorTs = showTrashed ? oldest?.deletedAt : oldest?.createdAt
    if (!oldest || !cursorTs) return
    const requestSeq = listRequestSeq.current
    setLoadingMore(true)
    try {
      const params = showTrashed ? new URLSearchParams() : buildListParams()
      params.set('before', `${cursorTs}|${oldest.id}`)
      const base = showTrashed ? '/workflows/trash' : '/workflows'
      const data = await api(`${base}?${params.toString()}`)
      if (listRequestSeq.current !== requestSeq) return
      const page = Array.isArray(data) ? (data as SavedWorkflow[]) : []
      setWorkflows(prev => [...prev, ...page])
      setHasMore(page.length === PAGE_SIZE)
    } catch (error) {
      if (listRequestSeq.current === requestSeq) {
        addToast(error instanceof Error ? error.message : t('workflowsDashboard.toastFailed'), 'error')
      }
    } finally {
      setLoadingMore(false)
    }
  }, [loadingMore, workflows, buildListParams, showTrashed, addToast, t])
  useEffect(() => {
    void load()
  }, [load, platformVersion])
  useEffect(() => {
    const id = setTimeout(() => setDebouncedQuery(activeTextSearch(query)), 300)
    return () => clearTimeout(id)
  }, [query])
  useLayoutEffect(() => {
    writeFlowsFilters({ tags: tagFilters, folder: folderFilter, query, sort, collapsedFolders })
  }, [tagFilters, folderFilter, query, sort, collapsedFolders])
  useEffect(() => {
    let cancelled = false
    void (async () => {
      try {
        const data = await api('/workflows/tags') as { tags?: unknown }
        const tags = Array.isArray(data?.tags) ? (data.tags as string[]) : []
        if (cancelled) return
        setTagOptions(tags)
        setTagFilters((current) => {
          const available = current.filter(tag => tags.includes(tag))
          return available.length === current.length ? current : available
        })
      } catch {
        if (!cancelled) setTagOptions([])
      }
    })()
    return () => { cancelled = true }
  }, [platformVersion])
  useEffect(() => {
    let cancelled = false
    void (async () => {
      try {
        const data = await api('/workflows/folders') as { folders?: unknown }
        const folders = Array.isArray(data?.folders) ? (data.folders as string[]) : []
        if (cancelled) return
        setFolderOptions(folders)
        setFolderFilter(current => (current !== '' && !folders.includes(current) ? '' : current))
      } catch {
        if (!cancelled) setFolderOptions([])
      }
    })()
    return () => { cancelled = true }
  }, [platformVersion])
  useEffect(() => {
    if (!showTrashed) {
      setRetentionDays(null)
      setTrashNowMs(null)
      return
    }
    let cancelled = false
    const openedAtMs = Date.now()
    setRetentionDays(null)
    setTrashNowMs(openedAtMs)
    void (async () => {
      try {
        const payload = await api('/org/config')
        const raw = orgConfigValue(payload, 'retention.deletedWorkflowsDays')
        if (cancelled) return
        const parsed = typeof raw === 'number' && Number.isFinite(raw) ? raw : DEFAULT_RETENTION_DAYS
        setRetentionDays(parsed)
      } catch {
        if (!cancelled) setRetentionDays(null)
      }
    })()
    return () => { cancelled = true }
  }, [showTrashed, platformVersion])
  useEffect(() => {
    let cancelled = false
    api(showTrashed ? '/workflows' : '/workflows/trash').then(
      (data) => { if (!cancelled) setOtherViewCount(Array.isArray(data) ? data.length : null) },
      () => { if (!cancelled) setOtherViewCount(null) },
    )
    return () => { cancelled = true }
  }, [showTrashed, platformVersion])
  // Scores arrive one row at a time; only a Health sort needs to react to them.
  const sortScores = sort.key === 'health' ? healthScores : NO_HEALTH_SCORES
  const visible = useMemo(() => {
    const locale = getResolvedLocale()
    const q = queryState.kind === 'valid' ? queryState.value.toLocaleLowerCase(locale) : ''
    const filtered = q
      ? workflows.filter(w => w.name.toLocaleLowerCase(locale).includes(q) || w.id.toLocaleLowerCase(locale).includes(q))
      : workflows
    return sortFlows(filtered, sort, sortScores, locale)
  }, [workflows, queryState, sort, sortScores])
  const visibleIds = useMemo(() => visible.map((w) => w.id), [visible])
  const allVisibleSelected = visibleIds.length > 0 && visibleIds.every((id) => selectedIds.has(id))
  const showToolbar =
    tagOptions.length > 0 ||
    folderOptions.length > 0 ||
    workflows.length > 1 ||
    tagFilters.length > 0 ||
    folderFilter !== '' ||
    query.trim() !== ''
  const soleTagFilter = tagFilters.length === 1 ? tagFilters[0] : undefined
  const hasActiveFilters = query.trim() !== '' || tagFilters.length > 0 || folderFilter !== ''
  const groups = useMemo<FolderGroup[]>(() => {
    const buckets = new Map<string, SavedWorkflow[]>()
    for (const workflow of visible) {
      const key = workflow.folder && workflow.folder.trim() ? workflow.folder : UNGROUPED
      const existing = buckets.get(key)
      if (existing) existing.push(workflow)
      else buckets.set(key, [workflow])
    }
    const named = [...buckets.keys()]
      .filter((key) => key !== UNGROUPED)
      .sort((a, b) => a.localeCompare(b, getResolvedLocale()))
    const ordered = buckets.has(UNGROUPED) ? [...named, UNGROUPED] : named
    return ordered.map((key) => ({ key, items: buckets.get(key) ?? [] }))
  }, [visible])
  const hasFolders = groups.some((group) => group.key !== UNGROUPED)
  const persistCollapsedFolders = useCallback((nextCollapsed: string[]) => {
    collapsedFoldersRef.current = nextCollapsed
    writeFlowsFilters({ tags: tagFilters, folder: folderFilter, query, sort, collapsedFolders: nextCollapsed })
  }, [folderFilter, query, sort, tagFilters])
  const toggleFolder = useCallback((key: string, open: boolean) => {
    const current = collapsedFoldersRef.current
    const nextCollapsed = updateCollapsedFolders(current, key, open)
    if (nextCollapsed !== current) persistCollapsedFolders(nextCollapsed)
    setCollapsedFolders(nextCollapsed)
  }, [persistCollapsedFolders])
  const rememberFolderToggle = useCallback((key: string, nextOpen: boolean) => {
    const current = collapsedFoldersRef.current
    const nextCollapsed = updateCollapsedFolders(current, key, nextOpen)
    if (nextCollapsed !== current) persistCollapsedFolders(nextCollapsed)
  }, [persistCollapsedFolders])
  const clearAllFilters = useCallback(() => {
    setQuery('')
    setDebouncedQuery('')
    setTagFilters([])
    setFolderFilter('')
  }, [])
  const moveToFolder = useCallback(
    async (workflowId: string, folderKey: string) => {
      const folder = folderKey === UNGROUPED ? null : folderKey
      const current = workflowsRef.current.find((w) => w.id === workflowId)
      if (!current) return
      const previousFolder = current.folder ?? null
      if (previousFolder === folder) return // already in this folder — no-op
      setWorkflows((prev) => prev.map((w) => (w.id === workflowId ? { ...w, folder } : w)))
      try {
        await api(`/workflows/${encodeURIComponent(workflowId)}/folder`, {
          method: 'POST',
          body: JSON.stringify({ folder }),
        })
        addToast(
          folder
            ? (t('workflowsDashboard.movedToFolder', { folder }))
            : (t('workflowsDashboard.movedToUngrouped')),
          'success',
        )
        bumpPlatformVersion(WORKFLOW_MUTATION_TAGS)
      } catch (err) {
        setWorkflows((prev) =>
          prev.map((w) => (w.id === workflowId ? { ...w, folder: previousFolder } : w)),
        )
        addToast(tApiError(err) || (t('workflowsDashboard.moveFailed')), 'error')
      }
    },
    [addToast, bumpPlatformVersion, t],
  )
  const setRowTag = useCallback(
    async (workflowId: string, tag: string, op: 'add' | 'remove') => {
      const current = workflowsRef.current.find((w) => w.id === workflowId)
      if (!current) return
      const prior = current.tags ?? []
      if (op === 'add' && prior.includes(tag)) return
      if (op === 'remove' && !prior.includes(tag)) return
      const next = op === 'add' ? [...prior, tag] : prior.filter((t) => t !== tag)
      setWorkflows((prev) => prev.map((w) => (w.id === workflowId ? { ...w, tags: next } : w)))
      try {
        await api(`/workflows/${encodeURIComponent(workflowId)}/tags`, {
          method: 'POST',
          // This route replaces the whole tag set; `next` is the intended
          // complete value, not a per-tag command.
          body: JSON.stringify({ tags: next }),
        })
        addToast(
          op === 'add'
            ? (t('workflowsDashboard.rowTagAdded', { tag }))
            : (t('workflowsDashboard.rowTagRemoved', { tag })),
          'success',
        )
        bumpPlatformVersion(WORKFLOW_MUTATION_TAGS)
      } catch (err) {
        setWorkflows((prev) => prev.map((w) => (w.id === workflowId ? { ...w, tags: prior } : w)))
        addToast(tApiError(err) || (t('workflowsDashboard.rowTagFailed')), 'error')
      }
    },
    [addToast, bumpPlatformVersion, t],
  )
  const commitNewFolder = useCallback(() => {
    const id = newFolderDropFor
    const name = newFolderDraft.trim()
    setNewFolderDropFor(null)
    setNewFolderDraft('')
    if (!id || !name) return
    void moveToFolder(id, name)
  }, [newFolderDropFor, newFolderDraft, moveToFolder])
  const cancelNewFolder = useCallback(() => {
    setNewFolderDropFor(null)
    setNewFolderDraft('')
  }, [])
  const renameFolder = useCallback(
    async (from: string, to: string) => {
      setRenamingFolder(null)
      const trimmed = to.trim()
      if (!trimmed || trimmed === from) return
      const affectedIds = new Set(workflowsRef.current.filter((w) => w.folder === from).map((w) => w.id))
      if (affectedIds.size === 0) return
      setWorkflows((prev) => prev.map((w) => (affectedIds.has(w.id) ? { ...w, folder: trimmed } : w)))
      try {
        await api('/workflows/folders/rename', {
          method: 'POST',
          body: JSON.stringify({ from, to: trimmed }),
        })
        addToast(t('workflowsDashboard.folderRenamed', { folder: trimmed }), 'success')
        bumpPlatformVersion(WORKFLOW_MUTATION_TAGS)
      } catch (err) {
        setWorkflows((prev) => prev.map((w) => (affectedIds.has(w.id) ? { ...w, folder: from } : w)))
        addToast(tApiError(err) || (t('workflowsDashboard.renameFailed')), 'error')
      }
    },
    [addToast, bumpPlatformVersion, t],
  )
  const deleteFolder = useCallback(
    async (folder: string) => {
      setConfirmDeleteFolder(null)
      const affectedIds = new Set(workflowsRef.current.filter((w) => w.folder === folder).map((w) => w.id))
      if (affectedIds.size === 0) return
      setWorkflows((prev) => prev.map((w) => (affectedIds.has(w.id) ? { ...w, folder: null } : w)))
      try {
        await api('/workflows/folders/delete', {
          method: 'POST',
          body: JSON.stringify({ folder }),
        })
        addToast(t('workflowsDashboard.folderDeleted'), 'success')
        bumpPlatformVersion(WORKFLOW_MUTATION_TAGS)
      } catch (err) {
        setWorkflows((prev) => prev.map((w) => (affectedIds.has(w.id) ? { ...w, folder } : w)))
        addToast(tApiError(err) || (t('workflowsDashboard.folderDeleteFailed')), 'error')
      }
    },
    [addToast, bumpPlatformVersion, t],
  )
  const renameTag = useCallback(
    async (from: string, to: string) => {
      setRenamingTag(false)
      const trimmed = to.trim()
      if (!trimmed || trimmed === from) return
      const idSet = new Set(workflowsRef.current.filter((w) => (w.tags ?? []).includes(from)).map((w) => w.id))
      const priorTags = new Map(workflowsRef.current.filter((w) => idSet.has(w.id)).map((w) => [w.id, w.tags ?? []]))
      setWorkflows((prev) =>
        prev.map((w) => {
          if (!idSet.has(w.id)) return w
          const next = (w.tags ?? []).filter((tg) => tg !== from)
          if (!next.includes(trimmed)) next.push(trimmed)
          return { ...w, tags: next }
        }),
      )
      setTagOptions((prev) => {
        const next = prev.filter((tg) => tg !== from)
        if (!next.includes(trimmed)) next.push(trimmed)
        return next.sort((a, b) => a.localeCompare(b, getResolvedLocale()))
      })
      setTagFilters((prev) => [...new Set(prev.map((tg) => (tg === from ? trimmed : tg)))])
      try {
        await api('/workflows/tags/rename', { method: 'POST', body: JSON.stringify({ from, to: trimmed }) })
        addToast(t('workflowsDashboard.tagRenamed', { tag: trimmed }), 'success')
        bumpPlatformVersion(WORKFLOW_MUTATION_TAGS)
      } catch (err) {
        setWorkflows((prev) => prev.map((w) => (priorTags.has(w.id) ? { ...w, tags: priorTags.get(w.id) ?? [] } : w)))
        setTagOptions((prev) => {
          const next = prev.filter((tg) => tg !== trimmed)
          if (!next.includes(from)) next.push(from)
          return next.sort((a, b) => a.localeCompare(b, getResolvedLocale()))
        })
        setTagFilters((prev) => [...new Set(prev.map((tg) => (tg === trimmed ? from : tg)))])
        addToast(tApiError(err) || (t('workflowsDashboard.renameTagFailed')), 'error')
      }
    },
    [addToast, bumpPlatformVersion, t],
  )
  const deleteTag = useCallback(
    async (tag: string) => {
      setConfirmDeleteTag(false)
      const idSet = new Set(workflowsRef.current.filter((w) => (w.tags ?? []).includes(tag)).map((w) => w.id))
      const priorTags = new Map(workflowsRef.current.filter((w) => idSet.has(w.id)).map((w) => [w.id, w.tags ?? []]))
      setWorkflows((prev) =>
        prev.map((w) => (idSet.has(w.id) ? { ...w, tags: (w.tags ?? []).filter((tg) => tg !== tag) } : w)),
      )
      setTagOptions((prev) => prev.filter((tg) => tg !== tag))
      setTagFilters((prev) => prev.filter((tg) => tg !== tag))
      try {
        await api('/workflows/tags/delete', { method: 'POST', body: JSON.stringify({ tag }) })
        addToast(t('workflowsDashboard.tagDeleted'), 'success')
        bumpPlatformVersion(WORKFLOW_MUTATION_TAGS)
      } catch (err) {
        setWorkflows((prev) => prev.map((w) => (priorTags.has(w.id) ? { ...w, tags: priorTags.get(w.id) ?? [] } : w)))
        setTagOptions((prev) => (prev.includes(tag) ? prev : [...prev, tag].sort((a, b) => a.localeCompare(b, getResolvedLocale()))))
        setTagFilters((prev) => (prev.includes(tag) ? prev : [...prev, tag]))
        addToast(tApiError(err) || (t('workflowsDashboard.deleteTagFailed')), 'error')
      }
    },
    [addToast, bumpPlatformVersion, t],
  )
  const resumeWorkflow = useCallback(
    async (workflowId: string) => {
      if (recoveryBusyRef.current.has(workflowId)) return
      const prior = workflowsRef.current.find((w) => w.id === workflowId)
      if (!prior) return
      recoveryBusyRef.current.add(workflowId)
      setRecoveryBusyIds((current) => new Set(current).add(workflowId))
      const wasPaused =
        prior.status === STATUS_PAUSED_CIRCUIT_BREAKER ||
        prior.status === STATUS_PAUSED_MANUAL ||
        prior.status === STATUS_PAUSED_UPSTREAM
      setWorkflows((prev) =>
        prev.map((w) => (w.id === workflowId ? { ...w, status: 'active', pausedReason: null } : w)),
      )
      try {
        const res = await api(
          `/workflows/${encodeURIComponent(workflowId)}/resume`,
          { method: 'POST' },
        ) as { backfilled?: number; remaining?: number }
        const backfilled = res?.backfilled ?? 0
        const remaining = res?.remaining ?? 0
        setWorkflows((prev) => prev.map((w) => (
          w.id === workflowId ? { ...w, bufferedTriggerCount: remaining } : w
        )))
        addToast(
          wasPaused
            ? remaining > 0
              ? t('workflowsDashboard.resumedWithRemaining', { count: backfilled, remaining })
              : backfilled > 0
                ? t('workflowsDashboard.resumedWithBackfill', { count: backfilled })
                : t('workflowsDashboard.resumed')
            : remaining > 0
              ? t('workflowsDashboard.backfillWithRemaining', { count: backfilled, remaining })
              : t('workflowsDashboard.backfillCompleted', { count: backfilled }),
          'success',
        )
        bumpPlatformVersion(WORKFLOW_MUTATION_TAGS)
      } catch (err) {
        setWorkflows((prev) =>
          prev.map((w) => (w.id === workflowId && prior
            ? { ...w, status: prior.status, pausedReason: prior.pausedReason }
            : w)),
        )
        // A refused resume can still move a manual pause to an upstream pause.
        bumpPlatformVersion(WORKFLOW_MUTATION_TAGS)
        addToast(tApiError(err) || t('workflowsDashboard.resumeFailed'), 'error')
      } finally {
        recoveryBusyRef.current.delete(workflowId)
        setRecoveryBusyIds((current) => {
          const next = new Set(current)
          next.delete(workflowId)
          return next
        })
      }
    },
    [addToast, bumpPlatformVersion, t],
  )
  const pauseWorkflow = useCallback(
    async (workflowId: string) => {
      if (recoveryBusyRef.current.has(workflowId)) return
      const prior = workflowsRef.current.find((w) => w.id === workflowId)
      if (!prior) return
      recoveryBusyRef.current.add(workflowId)
      setRecoveryBusyIds((current) => new Set(current).add(workflowId))
      setWorkflows((prev) =>
        prev.map((w) => (w.id === workflowId ? { ...w, status: STATUS_PAUSED_MANUAL, pausedReason: null } : w)),
      )
      try {
        await contractApi('POST /workflows/{id}/pause', `/workflows/${encodeURIComponent(workflowId)}/pause`, {},
          { guard: isPostWorkflowsIdPauseResponse })
        addToast(t('workflowsDashboard.paused'), 'success')
        bumpPlatformVersion(WORKFLOW_MUTATION_TAGS)
      } catch (err) {
        setWorkflows((prev) =>
          prev.map((w) => (w.id === workflowId ? { ...w, status: prior.status, pausedReason: prior.pausedReason } : w)),
        )
        addToast(tApiError(err) || t('workflowsDashboard.pauseFailed'), 'error')
      } finally {
        recoveryBusyRef.current.delete(workflowId)
        setRecoveryBusyIds((current) => {
          const next = new Set(current)
          next.delete(workflowId)
          return next
        })
      }
    },
    [addToast, bumpPlatformVersion, t],
  )
  const toggleSelected = useCallback((workflowId: string) => {
    setSelectedIds((prev) => {
      const next = new Set(prev)
      if (next.has(workflowId)) next.delete(workflowId)
      else next.add(workflowId)
      return next
    })
  }, [])
  const toggleSelectAll = useCallback(() => {
    setSelectedIds((prev) => {
      const all = visibleIds.length > 0 && visibleIds.every((id) => prev.has(id))
      return all ? new Set<string>() : new Set(visibleIds)
    })
  }, [visibleIds])
  const toggleSelectFolder = useCallback((items: SavedWorkflow[]) => {
    const ids = items.map((w) => w.id)
    setSelectedIds((prev) => {
      const all = ids.length > 0 && ids.every((id) => prev.has(id))
      const next = new Set(prev)
      for (const id of ids) {
        if (all) next.delete(id)
        else next.add(id)
      }
      return next
    })
  }, [])
  const bulkAssign = useCallback(
    async (folder: string | null) => {
      const ids = [...selectedIds]
      if (ids.length === 0) return
      const idSet = new Set(ids)
      const priorFolders = new Map(
        workflows.filter((w) => idSet.has(w.id)).map((w) => [w.id, w.folder ?? null]),
      )
      setWorkflows((prev) => prev.map((w) => (idSet.has(w.id) ? { ...w, folder } : w)))
      setSelectedIds(new Set())
      setSelectionMode(false)
      setBulkFolderDraft('')
      try {
        const result = (await api('/workflows/folders/assign', {
          method: 'POST',
          body: JSON.stringify({ workflowIds: ids, folder }),
        })) as { affected?: number }
        const count = typeof result?.affected === 'number' ? result.affected : ids.length
        addToast(
          folder
            ? (t('workflowsDashboard.bulkMoved', { folder, count }))
            : (t('workflowsDashboard.bulkMovedUngrouped', { count })),
          'success',
        )
        bumpPlatformVersion(WORKFLOW_MUTATION_TAGS)
      } catch (err) {
        setWorkflows((prev) =>
          prev.map((w) => (priorFolders.has(w.id) ? { ...w, folder: priorFolders.get(w.id) ?? null } : w)),
        )
        addToast(tApiError(err) || (t('workflowsDashboard.bulkMoveFailed')), 'error')
      }
    },
    [selectedIds, workflows, addToast, bumpPlatformVersion, t],
  )
  const bulkAssignTag = useCallback(
    async (op: 'add' | 'remove') => {
      const ids = [...selectedIds]
      const tag = bulkTagDraft.trim()
      if (ids.length === 0 || !tag) return
      const idSet = new Set(ids)
      const priorTags = new Map(
        workflows.filter((w) => idSet.has(w.id)).map((w) => [w.id, w.tags ?? []]),
      )
      setWorkflows((prev) =>
        prev.map((w) => {
          if (!idSet.has(w.id)) return w
          const current = w.tags ?? []
          const tags =
            op === 'add'
              ? current.includes(tag) ? current : [...current, tag]
              : current.filter((t) => t !== tag)
          return { ...w, tags }
        }),
      )
      setSelectedIds(new Set())
      setSelectionMode(false)
      setBulkTagDraft('')
      try {
        const result = (await api('/workflows/tags/assign', {
          method: 'POST',
          body: JSON.stringify({ workflowIds: ids, tag, remove: op === 'remove' }),
        })) as { affected?: number }
        const count = typeof result?.affected === 'number' ? result.affected : ids.length
        addToast(
          op === 'add'
            ? (t('workflowsDashboard.bulkTagAdded', { tag, count }))
            : (t('workflowsDashboard.bulkTagRemoved', { tag, count })),
          'success',
        )
        bumpPlatformVersion(WORKFLOW_MUTATION_TAGS)
      } catch (err) {
        setWorkflows((prev) =>
          prev.map((w) => (priorTags.has(w.id) ? { ...w, tags: priorTags.get(w.id) ?? [] } : w)),
        )
        addToast(tApiError(err) || (t('workflowsDashboard.bulkTagFailed')), 'error')
      }
    },
    [selectedIds, bulkTagDraft, workflows, addToast, bumpPlatformVersion, t],
  )
  // Delete and restore share one optimistic lifecycle: drop the row and its
  // selection at once, call the server, and put the row back if it refuses.
  const removeWorkflowOptimistically = useCallback(
    async (
      workflowId: string,
      request: () => Promise<unknown>,
      successKey: string,
      failureKey: string,
      successAction?: (workflow: SavedWorkflow) => { label: string; onClick: () => void },
    ) => {
      const current = workflowsRef.current.find((w) => w.id === workflowId)
      if (!current) return
      setWorkflows((prev) => prev.filter((w) => w.id !== workflowId))
      setSelectedIds((prev) => {
        if (!prev.has(workflowId)) return prev
        const next = new Set(prev)
        next.delete(workflowId)
        return next
      })
      try {
        await request()
        addToast(t(successKey, { name: current.name }), 'success', successAction?.(current))
        bumpPlatformVersion(WORKFLOW_MUTATION_TAGS)
      } catch (err) {
        setWorkflows((prev) => (prev.some((w) => w.id === workflowId) ? prev : [current, ...prev]))
        addToast(tApiError(err) || (t(failureKey)), 'error')
      }
    },
    [addToast, bumpPlatformVersion, t],
  )
  const restoreRequest = useCallback(
    (workflowId: string) => api(`/workflows/${encodeURIComponent(workflowId)}/restore`, { method: 'POST' }),
    [],
  )
  const undoDelete = useCallback(
    async (workflowId: string, name: string) => {
      try {
        await restoreRequest(workflowId)
        addToast(t('workflowsDashboard.workflowRestored', { name }), 'success')
        // The reload brings the row back in server order, whichever view is open.
        bumpPlatformVersion(WORKFLOW_MUTATION_TAGS)
      } catch (err) {
        addToast(tApiError(err) || t('workflowsDashboard.restoreFailed'), 'error')
      }
    },
    [addToast, bumpPlatformVersion, restoreRequest, t],
  )
  const deleteWorkflow = useCallback(
    async (workflowId: string) => {
      await removeWorkflowOptimistically(
        workflowId,
        () => api(`/workflows/${encodeURIComponent(workflowId)}`, { method: 'DELETE' }),
        'workflowsDashboard.workflowDeleted',
        'workflowsDashboard.deleteFailed',
        ({ id, name }) => ({ label: t('workflowsDashboard.undo'), onClick: () => void undoDelete(id, name) }),
      )
    },
    [removeWorkflowOptimistically, t, undoDelete],
  )
  const restoreWorkflow = useCallback(
    async (workflowId: string) => {
      await removeWorkflowOptimistically(
        workflowId,
        () => restoreRequest(workflowId),
        'workflowsDashboard.workflowRestored',
        'workflowsDashboard.restoreFailed',
      )
    },
    [removeWorkflowOptimistically, restoreRequest],
  )
  const bulkRestore = useCallback(
    async () => {
      const ids = [...selectedIds].filter((id) => workflows.some((w) => w.id === id))
      if (ids.length === 0) return
      const idSet = new Set(ids)
      setWorkflows((prev) => prev.filter((w) => !idSet.has(w.id)))
      setSelectedIds(new Set())
      const results = await Promise.allSettled(
        ids.map(restoreRequest),
      )
      const ok = results.filter((r) => r.status === 'fulfilled').length
      if (ok > 0) addToast(t('workflowsDashboard.bulkRestored', { count: ok }), 'success')
      if (ok < ids.length) addToast(t('workflowsDashboard.bulkRestoreFailed'), 'error')
      bumpPlatformVersion(WORKFLOW_MUTATION_TAGS)
    },
    [selectedIds, workflows, addToast, bumpPlatformVersion, restoreRequest, t],
  )
  const selectView = useCallback((trash: boolean) => {
    if (trash === showTrashed) return
    setOtherViewCount(workflowsRef.current.length)
    setShowTrashed(trash)
    setSelectionMode(false)
    setSelectedIds(new Set())
    setWorkflows([])
    setLoading(true)
  }, [showTrashed])
  const openViewLabel = countLabel(loading && workflows.length === 0 ? null : workflows.length, hasMore)
  const otherViewLabel = countLabel(otherViewCount, otherViewCount === PAGE_SIZE)
  const activeCountLabel = showTrashed ? otherViewLabel : openViewLabel
  const trashCountLabel = showTrashed ? openViewLabel : otherViewLabel
  return {
    activeCountLabel, allVisibleSelected, bulkAssign, bulkAssignTag, bulkFolderDraft, bulkRestore, bulkTagDraft,
    canWrite, cancelNewFolder, clearAllFilters, collapsedFolders, commitNewFolder,
    confirmDeleteFolder, confirmDeleteTag, deleteFolder,
    deleteTag, deleteWorkflow, draggingId, dropTarget, folderFilter, folderOptions, groups,
    hasActiveFilters, hasFolders, hasMore, load, loadError, loadMore, loading, loadingMore,
    moveToFolder, newFolderDraft, newFolderDropFor, newFolderHover, onCreate, onOpen, pauseWorkflow,
    persistCollapsedFolders, query, searchHint, searchInvalid, recoveryBusyIds, renameDraft, renameFolder, renameTag,
    renamingFolder, renamingTag, restoreWorkflow, resumeWorkflow, selectedIds,
    selectionMode, setBulkFolderDraft, setBulkTagDraft, setConfirmDeleteFolder,
    selectView, setConfirmDeleteTag, setDraggingId, setDropTarget,
    setFolderFilter, setNewFolderDraft, setNewFolderDropFor, setNewFolderHover, setQuery,
    setRenameDraft, setRenamingFolder, setRenamingTag, setSelectedIds, setSelectionMode,
    toggleSort, reportHealthScore, setTagFilters, setTagRenameDraft, setRowTag, showToolbar,
    showTrashed, soleTagFilter, sort, t, tagFilters, tagOptions, tagRenameDraft,
    toggleFolder, toggleSelectAll, toggleSelectFolder, toggleSelected,
    rememberFolderToggle, trashCountLabel, trashNowMs, retentionDays, visible, visibleIds, workflows,
  }
}
export type WorkflowsDashboardController = ReturnType<typeof useWorkflowsDashboardController>
export function WorkflowsDashboard(props: WorkflowsDashboardProps) {
  return <WorkflowsDashboardView model={useWorkflowsDashboardController(props)} />
}
