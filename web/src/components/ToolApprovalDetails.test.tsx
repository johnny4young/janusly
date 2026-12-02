import { render, screen } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

import type { ToolApprovalRequest } from '../run-observability'
import { ToolApprovalDetails } from './ToolApprovalDetails'

const request: ToolApprovalRequest = {
  approvalId: 'a1', tool: 'email.send', params: { to: 'ops@example.com' }, paramsDigest: 'd',
  maskedPaths: [], requesterIds: ['viewer'], eligibleApprovers: 1, requiredApprovals: 1,
}

describe('<ToolApprovalDetails />', () => {
  it.each([
    [true, 'Not allowed'],
    [false, 'Allowed'],
  ])('states the org self-approval policy (second person required: %s)', (requireSecondPerson, copy) => {
    render(<ToolApprovalDetails nodeId="n" request={request} requireSecondPerson={requireSecondPerson} />)
    expect(screen.getByTestId('tool-approval-policy-n')).toHaveTextContent(`Self-approval${copy}`)
  })

  it('omits the self-approval row until the policy is known', () => {
    render(<ToolApprovalDetails nodeId="n" request={request} requireSecondPerson={null} />)
    expect(screen.getByTestId('tool-approval-policy-n')).not.toHaveTextContent('Self-approval')
  })
})
