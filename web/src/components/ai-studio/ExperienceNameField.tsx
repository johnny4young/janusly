import { useT } from '../../i18n'
import { FormField, TextInput } from '../ui/Form'
import type { AiStudioModel } from './useAiStudioController'

/** The only edit a reused or adapted experience allows; changing it ends the current proposal. */
export function ExperienceNameField({ model }: { model: AiStudioModel }) {
  const { t } = useT()
  const { experienceName, experienceNameValid, experienceNameRef, replaceExperienceName, authoringLoading } = model
  return (
    <FormField
      label={t('aiStudio.experience.name')}
      hint={experienceNameValid ? t('aiStudio.experience.nameHint') : undefined}
      error={experienceNameValid ? undefined : t('aiStudio.experience.nameHint')}
    >
      {props => (
        <TextInput
          {...props}
          ref={experienceNameRef}
          value={experienceName}
          maxLength={200}
          disabled={authoringLoading === 'apply'}
          onChange={event => replaceExperienceName(event.target.value)}
        />
      )}
    </FormField>
  )
}
