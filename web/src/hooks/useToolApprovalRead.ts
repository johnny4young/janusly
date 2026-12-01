import { useEffect, useState } from 'react'
import { contractApi } from '../api'
import { isGetNeedsYouToolApprovalsApprovalIdResponse } from '../lib/api-guards/operations/GetNeedsYouToolApprovalsApprovalId'
import type { ApiResponse } from '../lib/api-types.generated'

export type ToolApprovalRead = ApiResponse<'GET /needs-you/tool-approvals/{approvalId}'>

/**
 * The server's read of one tool approval, read again when refreshKey changes.
 * read is null while loading or after a failure; failed says which.
 */
export function useToolApprovalRead(approvalId: string | null, refreshKey: string | number): { read: ToolApprovalRead | null; failed: boolean } {
  const [state, setState] = useState<{ id: string; read: ToolApprovalRead | null } | null>(null)
  useEffect(() => {
    if (!approvalId) return
    const controller = new AbortController()
    contractApi(
      'GET /needs-you/tool-approvals/{approvalId}',
      `/v1/needs-you/tool-approvals/${encodeURIComponent(approvalId)}`,
      undefined,
      { signal: controller.signal, guard: isGetNeedsYouToolApprovalsApprovalIdResponse },
    ).then(
      (read) => setState({ id: approvalId, read }),
      () => { if (!controller.signal.aborted) setState({ id: approvalId, read: null }) },
    )
    return () => controller.abort()
  }, [approvalId, refreshKey])
  const current = state?.id === approvalId ? state : null
  return { read: current?.read ?? null, failed: current !== null && current.read === null }
}
