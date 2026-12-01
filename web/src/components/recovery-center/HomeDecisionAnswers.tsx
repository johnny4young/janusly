/**
 * Answers that are not a yes or no: a form, a handoff question and an agent
 * draft, each in the decision pane.
 */

import { lazy, Suspense, useEffect, useState } from 'react'

import { api, contractApi } from '../../api'
import { I18nNamespaceGate, tApiError, useT } from '../../i18n'
import { isGetHandoffsHandoffIdResponse } from '../../lib/api-guards/operations/GetHandoffsHandoffId'
import { isGetStatusResponse } from '../../lib/api-guards/operations/GetStatus'
import { isPostHandoffsHandoffIdAnswerResponse } from '../../lib/api-guards/operations/PostHandoffsHandoffIdAnswer'
import type { ApiResponse, NeedsYouItem } from '../../lib/api-types.generated'
import { parseRunStatusSnapshot } from '../../lib/run-status-contract'
import { readHumanFormWaiting, type HumanFormWaiting } from '../../lib/human-form-waiting'
import { useWorkflowStore } from '../../store'
import type { ActiveTab } from '../../types'
import { useActorNames } from '../agent-actors'
import type { HomeDraftReview } from '../RecoveryCenterPanel'
import { FormField, TextAreaControl } from '../ui/Form'
import { DECIDED_TAGS, DecisionActions, type ActionSpec } from './decision-detail-parts'

// The form renderer and the draft review load only when opened.
const HumanFormDialog = lazy(() => import('../HumanFormDialog').then((module) => ({ default: module.HumanFormDialog })))
const PublishRequestDetail = lazy(() => import('../PublishRequestDetail').then((module) => ({ default: module.PublishRequestDetail })))

type FormItem = Extract<NeedsYouItem, { kind: 'approval' | 'human_form' }>
type Handoff = ApiResponse<'GET /handoffs/{handoffId}'>['handoff']

type FormRead = { status: 'loading' } | { status: 'error' } | { status: 'ready'; form: HumanFormWaiting | null }

/** The form the run waits on, read from the run so its schema and one-use token are current. */
function useWaitingForm(runId: string, nodeId: string): FormRead {
  const [read, setRead] = useState<FormRead>({ status: 'loading' })
  useEffect(() => {
    const controller = new AbortController()
    contractApi('GET /status', `/status?runId=${encodeURIComponent(runId)}&eventsLimit=1`, undefined, { signal: controller.signal, guard: isGetStatusResponse })
      .then((payload) => {
        const node = parseRunStatusSnapshot(payload, runId)?.nodes.find((entry) => entry.nodeId === nodeId)
        setRead({ status: 'ready', form: node ? readHumanFormWaiting(node) : null })
      })
      .catch(() => { if (!controller.signal.aborted) setRead({ status: 'error' }) })
    return () => controller.abort()
  }, [runId, nodeId])
  return read
}

/** The form and the draft review reuse workspace copy that Home does not load up front. */
export function HomeFormAnswer(props: { item: FormItem; open?: ActionSpec }) {
  return <I18nNamespaceGate namespace="workspace"><FormAnswer {...props} /></I18nNamespaceGate>
}

function FormAnswer({ item, open: openRun }: { item: FormItem; open?: ActionSpec }) {
  const { t } = useT()
  const read = useWaitingForm(item.runId, item.nodeId)
  const addToast = useWorkflowStore((state) => state.addToast)
  const bumpPlatformVersion = useWorkflowStore((state) => state.bumpPlatformVersion)
  const [open, setOpen] = useState(false)
  // The resume token is spent once the form is sent.
  const [sent, setSent] = useState(false)
  const [submitting, setSubmitting] = useState(false)
  const [serverErrors, setServerErrors] = useState<string[] | undefined>()
  const form = read.status === 'ready' ? read.form : null

  const submit = async (input: unknown) => {
    if (!form) return
    setSubmitting(true)
    try {
      // raw-api: the unversioned route answers with per-field errors the form shows next to each field.
      const result = await api('/resume', {
        method: 'POST', body: JSON.stringify({ runId: item.runId, nodeId: item.nodeId, input, resumeToken: form.resumeToken }),
      }) as { errors?: string[] }
      if (result.errors && result.errors.length > 0) {
        setServerErrors(result.errors)
        return
      }
      setOpen(false)
      setSent(true)
      addToast(t('home.detail.toast.submitted', { title: item.title }), 'success')
      bumpPlatformVersion(DECIDED_TAGS)
    } catch (error) {
      setServerErrors([tApiError(error) || t('toasts.formSubmitFailed')])
    } finally {
      setSubmitting(false)
    }
  }

  if (read.status === 'loading') return <p className="we-home-detail__loading" role="status">{t('common.loading')}</p>
  return (
    <>
      {form?.description && <p className="we-home-detail__muted" data-testid="home-detail-form-description">{form.description}</p>}
      {read.status === 'error' && <p className="we-home-detail__error" role="alert" data-testid="home-detail-read-failed">{t('home.detail.readFailed')}</p>}
      {read.status === 'ready' && !form && <p className="we-home-detail__muted" data-testid="home-detail-form-unavailable">{t('home.detail.form.unavailable')}</p>}
      <DecisionActions
        approve={form ? { label: t('rightPanel.runs.fillForm'), onClick: () => setOpen(true), disabled: sent, testId: 'home-detail-fill-form' } : undefined}
        open={openRun}
      />
      {open && form && (
        <Suspense fallback={null}>
          <HumanFormDialog
            title={form.title ?? item.title}
            description={form.description}
            schema={form.schema}
            initialValues={form.initialValues}
            serverErrors={serverErrors}
            submitting={submitting}
            onSubmit={submit}
            onCancel={() => { setOpen(false); setServerErrors(undefined) }}
          />
        </Suspense>
      )}
    </>
  )
}

export function HomeHandoffAnswer({ item }: { item: Extract<NeedsYouItem, { kind: 'handoff' }> }) {
  const { t } = useT()
  const addToast = useWorkflowStore((state) => state.addToast)
  const bumpPlatformVersion = useWorkflowStore((state) => state.bumpPlatformVersion)
  const [handoff, setHandoff] = useState<Handoff | null>(null)
  const [readFailed, setReadFailed] = useState(false)
  const [answer, setAnswer] = useState('')
  const [sending, setSending] = useState(false)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    const controller = new AbortController()
    contractApi('GET /handoffs/{handoffId}', `/v1/handoffs/${encodeURIComponent(item.id)}`, undefined, {
      signal: controller.signal, guard: isGetHandoffsHandoffIdResponse,
    }).then((data) => setHandoff(data.handoff), () => { if (!controller.signal.aborted) setReadFailed(true) })
    return () => controller.abort()
  }, [item.id])

  const send = async () => {
    const trimmed = answer.trim()
    if (!trimmed) return
    setSending(true)
    setError(null)
    try {
      const result = await contractApi('POST /handoffs/{handoffId}/answer', `/v1/handoffs/${encodeURIComponent(item.id)}/answer`,
        { answer: trimmed }, { guard: isPostHandoffsHandoffIdAnswerResponse })
      setHandoff(result.handoff)
      addToast(t(result.handoff.outcome?.kind === 'handoff' ? 'home.detail.handoff.followUp' : 'home.detail.handoff.finished'), 'success')
      bumpPlatformVersion(DECIDED_TAGS)
    } catch (caught) {
      setError(tApiError(caught) || t('home.detail.handoff.failed'))
    } finally {
      setSending(false)
    }
  }

  // Earlier rounds of the same draft, so the next answer has their context.
  return (
    <>
      {readFailed && <p className="we-home-detail__muted" role="status" data-testid="home-detail-handoff-read-failed">{t('home.detail.handoff.readFailed')}</p>}
      {handoff && handoff.answers.length > 0 && (
        <ol className="we-home-detail__rounds" data-testid="home-detail-handoff-rounds">
          {handoff.answers.map((given, index) => (
            <li key={index}><span>{handoff.questions[index]}</span><b>{given}</b></li>
          ))}
        </ol>
      )}
      <FormField label={t('home.detail.handoff.label')} error={error ?? undefined}>
        {(control) => (
          <TextAreaControl
            {...control}
            rows={3}
            value={answer}
            onChange={(event) => setAnswer(event.target.value)}
            disabled={sending}
            data-testid="home-detail-handoff-answer"
          />
        )}
      </FormField>
      <DecisionActions
        approve={{
          label: t('home.detail.handoff.send'), onClick: () => void send(), busy: sending,
          disabled: answer.trim() === '' || (handoff !== null && handoff.status !== 'open'), testId: 'home-detail-handoff-send',
        }}
        note={t('home.detail.firstWins')}
      />
    </>
  )
}

type PublishAnswerProps = {
  item: Extract<NeedsYouItem, { kind: 'publish_request' }>
  review: HomeDraftReview
  onOpenRun: (id: string, targetTab?: ActiveTab) => void | Promise<void>
}

export function HomePublishAnswer(props: PublishAnswerProps) {
  return <I18nNamespaceGate namespace="workspace"><PublishAnswer {...props} /></I18nNamespaceGate>
}

function PublishAnswer({ item, review, onOpenRun }: PublishAnswerProps) {
  const names = useActorNames(review.canReadMembers)
  const bumpPlatformVersion = useWorkflowStore((state) => state.bumpPlatformVersion)
  return (
    <PublishRequestDetail
      id={item.id}
      names={names}
      embedded
      onDecided={() => bumpPlatformVersion(DECIDED_TAGS)}
      onOpenWorkflow={review.onOpenWorkflow}
      onOpenWorkflowVersion={review.onOpenWorkflowVersion}
      onOpenRun={onOpenRun}
    />
  )
}
