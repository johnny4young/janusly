import { BriefFacts } from '../BriefFacts'
import { AlertTriangle, Sparkles, Workflow } from 'lucide-react'
import { formatAiModeLabel } from '../../constants'
import { useT } from '../../i18n'
import { Button } from '../ui/Button'
import { FormActions, FormDisclosure, FormField, TextInput } from '../ui/Form'
import { StatusSummary } from '../ui/StatusSummary'
import { CostEstimateChip } from './CostEstimateChip'
import { ExperienceNameField } from './ExperienceNameField'
import {
  CATALOG_WARNING_COPY,
  MAX_AUTHORING_PROMPT_CHARS,
  MAX_CLARIFICATION_ANSWER_CHARS,
  totalCatalogCapabilities,
} from './model'
import type { AiStudioModel } from './useAiStudioController'

// The four authoring stages — intent, capability binding, proposal, apply —
// plus the authoring error banner that follows them.
export function AuthoringStages({ model }: { model: AiStudioModel }) {
  const { t } = useT()
  const {
    health,
    prompt,
    promptRef,
    replacePrompt,
    starterPrompts,
    authoringLoading,
    compileBrief,
    briefCompilation,
    clarificationAnswers,
    answerClarification,
    catalog,
    catalogLoading,
    catalogError,
    proposal,
    experienceAvailable,
    experienceNameValid,
    buildProposal,
    applied,
    onViewCanvas,
    authoringError,
  } = model
  return (
    <>
      <section className="we-card ai-authoring-stage">
        <div className="split-row">
          <div>
            <div className="section-kicker">{t('aiStudio.steps.intent')}</div>
            <strong>{t('aiStudio.tellHeading')}</strong>
          </div>
          <span className="mode-pill mode-pill-neutral">{t('aiStudio.brief.localCompiler')}</span>
        </div>

        <FormField
          id="ai-authoring-intent"
          label={t('aiStudio.brief.promptLabel')}
          hint={t('aiStudio.brief.promptHint')}
          required
        >
          {(controlProps) => (
            <textarea
              {...controlProps}
              ref={promptRef}
              className="ai-studio-prompt"
              value={prompt}
              maxLength={MAX_AUTHORING_PROMPT_CHARS}
              disabled={authoringLoading !== null}
              onChange={(event) => { replacePrompt(event.target.value) }}
              placeholder={t('aiStudio.placeholder')}
            />
          )}
        </FormField>

        <div className="suggestion-row" aria-label={t('aiStudio.examplesAria')}>
          {starterPrompts.map((starter) => (
            <Button
              key={starter}
              size="sm"
              variant="ghost"
              disabled={authoringLoading !== null}
              onClick={() => { replacePrompt(starter) }}
            >
              {starter.slice(0, 34)}…
            </Button>
          ))}
        </div>

        <FormActions>
          <Button
            variant="primary"
            leadingIcon={<Sparkles size={16} />}
            loading={authoringLoading === 'compile'}
            loadingLabel={t('aiStudio.brief.compiling')}
            disabled={!prompt.trim() || authoringLoading !== null}
            onClick={() => { void compileBrief() }}
          >
            {t('aiStudio.brief.compile')}
          </Button>
        </FormActions>

        {briefCompilation && (
          <div className="ai-brief-summary" data-testid="intent-brief">
            <BriefFacts brief={briefCompilation.brief} />
            {briefCompilation.clarifyingQuestions.length > 0 && (
              <StatusSummary
                tone="info"
                title={t('aiStudio.brief.questions')}
                description={(
                  <ol className="ai-brief-questions">
                    {briefCompilation.clarifyingQuestions.slice(0, 3).map((question, index) => (
                      <li key={question}>
                        <span>{question}</span>
                        <TextInput
                          aria-label={question}
                          value={clarificationAnswers[index] ?? ''}
                          maxLength={MAX_CLARIFICATION_ANSWER_CHARS}
                          disabled={authoringLoading !== null}
                          placeholder={t('aiStudio.brief.answerPlaceholder')}
                          onChange={(event) => { answerClarification(index, event.target.value) }}
                        />
                      </li>
                    ))}
                  </ol>
                )}
                actions={(
                  <Button
                    loading={authoringLoading === 'compile'}
                    disabled={
                      !briefCompilation.clarifyingQuestions.some((_, index) => (
                        Boolean(clarificationAnswers[index]?.trim())
                      )) || authoringLoading !== null
                    }
                    onClick={() => { void compileBrief() }}
                  >
                    {t('aiStudio.brief.recompile')}
                  </Button>
                )}
              />
            )}
            <FormDisclosure summary={t('aiStudio.brief.details')}>
              <BriefFacts brief={briefCompilation.brief} details />
            </FormDisclosure>
          </div>
        )}
      </section>

      <section className="we-card ai-authoring-stage">
        <div className="split-row">
          <div>
            <div className="section-kicker">{t('aiStudio.steps.binding')}</div>
            <strong>{t('aiStudio.binding.heading')}</strong>
          </div>
          {catalog && (
            <span className="mode-pill mode-pill-neutral">
              {t('aiStudio.catalog.count', { count: totalCatalogCapabilities(catalog) })}
            </span>
          )}
        </div>

        {catalogLoading && <StatusSummary title={t('aiStudio.catalog.loading')} />}
        {catalogError && (
          <StatusSummary
            role="alert"
            tone="danger"
            title={t('aiStudio.catalog.loadFailed')}
            description={catalogError}
          />
        )}
        {catalog && (
          <>
            <dl className="ai-catalog-summary" data-testid="capability-catalog-summary">
              <div><dt>{t('aiStudio.catalog.tools')}</dt><dd>{catalog.builtinTools.length}</dd></div>
              <div><dt>{t('aiStudio.catalog.mcp')}</dt><dd>{catalog.mcpTools.length}</dd></div>
              <div><dt>{t('aiStudio.catalog.credentials')}</dt><dd>{catalog.credentials.length}</dd></div>
              <div><dt>{t('aiStudio.catalog.workflows')}</dt><dd>{catalog.subworkflows.length}</dd></div>
            </dl>
            {catalog.warnings.length > 0 && (
              <StatusSummary
                tone="warning"
                icon={<AlertTriangle size={16} />}
                title={t('aiStudio.catalog.degraded')}
                description={catalog.warnings.map((warning) => {
                  const copy = CATALOG_WARNING_COPY[warning]
                  return copy
                    ? `${t(copy[0])}: ${t(copy[1])}`
                    : warning
                }).join(' · ')}
              />
            )}
          </>
        )}

      </section>

      <section className="we-card ai-authoring-stage">
        <div className="split-row">
          <div>
            <div className="section-kicker">{t('aiStudio.steps.proposal')}</div>
            <strong>{t('aiStudio.proposal.heading')}</strong>
          </div>
          {proposal && (
            <span className={'mode-pill mode-pill-' + proposal.mode}>
              {proposal.experienceDecision ? t(`aiStudio.experience.mode.${proposal.experienceDecision.mode}`) : formatAiModeLabel(proposal.mode)}
            </span>
          )}
        </div>

        <p className="helper-text">{t('aiStudio.proposal.body')}</p>
        {experienceAvailable && <ExperienceNameField model={model} />}
        <FormActions>
          <Button
            variant="primary"
            leadingIcon={<Workflow size={16} />}
            loading={authoringLoading === 'propose'}
            loadingLabel={t('aiStudio.proposal.building')}
            disabled={!briefCompilation?.complete || !catalog || !experienceNameValid || authoringLoading !== null}
            onClick={() => { void buildProposal() }}
            trailingIcon={<CostEstimateChip action="proposal" model={health?.model} />}
          >
            {t('aiStudio.proposal.build')}
          </Button>
        </FormActions>

      </section>

      <section className="we-card ai-authoring-stage ai-proposal-apply">
        <div>
          <div className="section-kicker">{t('aiStudio.steps.apply')}</div>
          <strong>{t('aiStudio.apply.heading')}</strong>
          <p className="helper-text">{t('aiStudio.apply.body')}</p>
        </div>
        {applied && (
          <>
            <StatusSummary
              role="status"
              tone="success"
              title={t('aiStudio.apply.applied')}
              description={t('aiStudio.apply.appliedBody')}
            />
            <FormActions>
              <Button variant="secondary" onClick={onViewCanvas}>
                {t('aiStudio.apply.viewCanvas')}
              </Button>
            </FormActions>
          </>
        )}
      </section>

      {authoringError && (
        <StatusSummary role="alert" tone="danger" title={t('aiStudio.authoring.failed')} description={authoringError} />
      )}
    </>
  )
}
