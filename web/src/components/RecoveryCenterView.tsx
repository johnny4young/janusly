import { lazy, Suspense, useMemo, useRef, useState } from 'react'
import { OnboardingReplayButton } from './OnboardingReplayButton'
import { OnboardingBanner } from './OnboardingBanner'
import { RecoveryCenterHero } from './recovery-center/RecoveryCenterHero'
import { RecoveryLabEntry } from './recovery-center/RecoveryCenterEmptyState'
import { HomeActNow } from './recovery-center/HomeActNow'
import { HomeBudgetBanner } from './recovery-center/HomeBudgetBanner'
import { HomeDecisionInbox } from './recovery-center/HomeDecisionInbox'
import { HomeDecisionPreview } from './recovery-center/HomeDecisionPreview'
import { HomeHealthSummary } from './recovery-center/HomeHealthSummary'
import { HomeOperatorField } from './recovery-center/HomeOperatorField'
import { decisionKey, decisionTarget, firstDecision } from './recovery-center/decision-inbox-model'
import { downtimeSeverity, type RecommendedAction } from './recovery-center/recovery-center-model'
import { useT } from '../i18n'
import type { NeedsYouItem } from '../lib/api-types.generated'
import { useWorkflowStore } from '../store'
import type { RecoveryCenterController } from './RecoveryCenterPanel'

const HomeInvestigationPanel = lazy(() => import('./recovery-center/HomeInvestigationPanel').then((module) => ({
  default: module.HomeInvestigationPanel,
})))

export function RecoveryCenterView({ model }: { model: RecoveryCenterController }) {
  const { t } = useT()
  const {
    actNow, allClear, allClearDowntimeOverride, bumpPlatformVersion,
    celebrationTrigger, dismissIntro, displayName, greeting, handleRecommendedAction,
    healthScore, longestOpen, memoryPurgeCountdownLabel,
    metrics, metricsError, metricsLoading, metricsStatus, needsYou, nowMs, onOpenActivity,
    onOpenMemoryGovernance, onOpenRecoveryCase, onOpenRecoveryQueue, onOpenRun, onOpenTab, onStartRecoveryDrill,
    openDeadLetters, openFailureCount, operatorBriefStatus, operatorBriefWarnings, operatorWins,
    recoveryClearEligible, showOnboarding, streak, userId,
  } = model
  const orgId = useWorkflowStore((state) => state.orgId)
  // Bound to the workspace it was opened in: a switch unmounts it and aborts its read.
  const [opened, setOpened] = useState<{ action: RecommendedAction; orgId: string | null } | null>(null)
  const investigating = opened?.orgId === orgId ? opened.action : null
  const investigateTrigger = useRef<HTMLElement | null>(null)
  const investigate = (action: RecommendedAction) => {
    investigateTrigger.current = document.activeElement instanceof HTMLElement ? document.activeElement : null
    setOpened({ action, orgId })
  }
  const closeInvestigation = () => {
    setOpened(null)
    investigateTrigger.current?.focus()
  }

  const items = useMemo(() => needsYou.status === 'ready' ? needsYou.inbox.items : [], [needsYou])
  const [picked, setPicked] = useState<string | null>(null)
  // A decided or vanished pick falls back to the first row, as the list orders them.
  const fallback = useMemo(() => firstDecision(items, 'all'), [items])
  const selected = items.find((item) => decisionKey(item) === picked) ?? fallback
  const openDecision = (item: NeedsYouItem) => {
    const target = decisionTarget(item)
    if (target?.kind === 'run') void onOpenRun(target.runId)
    else if (target?.kind === 'recovery') onOpenRecoveryCase(target.caseId)
    else if (target?.kind === 'draft') onOpenTab('publishRequests')
    else if (target?.kind === 'session') onOpenTab('multiAgent')
  }

  const operator = (
    <HomeOperatorField
      key={orgId}
      openFailures={openDeadLetters}
      onOpenTab={onOpenTab}
      onOpenRun={onOpenRun}
      onOpenRecoveryQueue={onOpenRecoveryQueue}
    />
  )

  // Ranked work that is not a decision, then health; beside the inbox, or under the first-run intro.
  const secondary = (
    <>
      <HomeActNow
        actions={actNow}
        status={operatorBriefStatus}
        warnings={operatorBriefWarnings}
        onSelectAction={handleRecommendedAction}
        onInvestigate={investigate}
      />
      <HomeHealthSummary
        healthScore={healthScore}
        metricsStatus={metricsStatus}
        openFailures={openFailureCount}
        pendingWork={items.length + actNow.length}
        longestOpenMs={longestOpen?.durationMs}
        longestOpenSeverity={downtimeSeverity(longestOpen?.createdAt, nowMs)}
        successRateDisplay={metrics?.successRate.display}
        onOpenRuns={() => onOpenTab('runs')}
        onOpenRecoveryQueue={() => onOpenRecoveryQueue()}
        onRefreshStatus={bumpPlatformVersion}
      />
    </>
  )

  return (
    <div className="we-recovery-center-panel we-recovery-center-panel--operator">
      <RecoveryCenterHero
        salutation={greeting.salutation}
        subline={greeting.subline}
        displayName={displayName}
        decisions={needsYou.status === 'ready' ? items : null}
        healthScore={healthScore}
        openFailures={openFailureCount}
        metricsStatus={metricsStatus}
        streak={streak}
        allClear={allClear && recoveryClearEligible}
        allClearDowntimeMs={allClearDowntimeOverride ?? metrics?.downtimeEndedMs}
        celebrationTrigger={celebrationTrigger}
        personalWins={operatorWins}
        memoryPurgeCountdown={memoryPurgeCountdownLabel}
        operator={operator}
        onOpenMemoryGovernance={onOpenMemoryGovernance}
      />

      <HomeBudgetBanner onOpenTab={onOpenTab} />

      {showOnboarding ? (
        <>
          <RecoveryLabEntry
            onOpenStudio={() => onOpenTab('ai-studio')}
            onOpenRecipes={() => onOpenTab('templates')}
            onStartDrill={onStartRecoveryDrill}
            onDismiss={dismissIntro}
          />
          <OnboardingBanner onOpenTab={onOpenTab} />
          {secondary}
        </>
      ) : (
        <div className="we-home-grid">
          <div className="we-home-grid__main">
            <HomeDecisionInbox
              key={orgId}
              read={needsYou}
              userId={userId}
              selectedKey={selected ? decisionKey(selected) : null}
              onSelect={(item) => setPicked(decisionKey(item))}
              setup={<OnboardingBanner onOpenTab={onOpenTab} />}
              onOpenActivity={onOpenActivity}
            />
          </div>
          <div className="we-home-grid__side">
            {selected && (
              <HomeDecisionPreview key={decisionKey(selected)} item={selected} userId={userId} onOpen={openDecision} />
            )}
            {secondary}
          </div>
        </div>
      )}

      {metricsError && !metricsLoading && (
        <p className="we-recovery-center-error" role="status">
          {t('recoveryCenter.metricsUnavailable', { detail: metricsError })}
        </p>
      )}

      <OnboardingReplayButton />

      {investigating?.target.runId && (
        <Suspense fallback={null}>
          <HomeInvestigationPanel
            key={investigating.id}
            runId={investigating.target.runId}
            title={investigating.title}
            onClose={closeInvestigation}
            onOpenRun={onOpenRun}
            onOpenRecoveryQueue={onOpenRecoveryQueue}
          />
        </Suspense>
      )}
    </div>
  )
}
