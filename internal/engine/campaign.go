// Paced replay-campaign pump. The contract drains campaigns through
// delayed queue jobs with the Postgres due clock as the authority and a
// reconciler repairing lost publications; the runtime pumps that same due
// clock directly — no queue mirror to repair. Invariants preserved:
// one step performs at most one replay (pacing is never a loop sleep),
// the dispatch claim pushes the clock forward atomically so concurrent
// pumps can't double-dispatch, item leases carry a claim token, and
// cancellation stops new claims while an in-flight item finishes
// truthfully.
package engine

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"time"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgtype"

	"github.com/johnny4young/janusly/internal/audit"
	"github.com/johnny4young/janusly/internal/observability"
	"github.com/johnny4young/janusly/internal/store"
)

// The campaign pump's audit actions exist in the contract too, but are
// written by its UNTYPED system writer (deps.audit in replay-campaign.ts),
// so they sit outside the typed AuditAction catalog the runtime extracted —
// they register here rather than counting against the contract pin.
func init() {
	audit.RegisterRuntimeAction("recovery.campaign.completed")
	audit.RegisterRuntimeAction("recovery.campaign.item_replayed")
	audit.RegisterRuntimeAction("recovery.campaign.item_failed")
}

// campaignSystemActor mirrors the contract's completion-audit actor.
const campaignSystemActor = "system:replay-campaign"

func (e *Engine) auditCampaignCompleted(ctx context.Context, campaign store.ReplayCampaign) {
	e.audit.SystemWrite(ctx, e.pool, campaign.OrgID, campaignSystemActor,
		"recovery.campaign.completed", audit.Options{
			TargetType: "replay_campaign", TargetID: campaign.ID,
			Metadata: map[string]any{
				"replayed": campaign.ReplayedCount, "failed": campaign.FailedCount,
				"cancelled": campaign.CancelledCount,
			},
		})
}

// ReplayItemFailureCode maps an item's stored error to a stable code: the text
// can wrap internal detail, so it stays in the database and the audit trail.
func ReplayItemFailureCode(message string) string {
	for _, confirmation := range loopConfirmationMessages {
		if message == confirmation {
			return "loop_confirmation_required"
		}
	}
	switch message {
	case ErrRedriveRerunExists.Error():
		return "rerun_exists"
	case ErrRedriveCancelledAncestor.Error():
		return "parent_cancelled"
	case ErrRedriveConflict.Error():
		return "already_claimed"
	case ErrDeadLetterNotFound.Error():
		return "not_found"
	}
	return "replay_failed"
}

// ProcessDueReplayCampaignStep claims ONE due running campaign and drains
// at most one item. Returns false when nothing was due.
func (e *Engine) ProcessDueReplayCampaignStep(ctx context.Context) (bool, error) {
	q := store.New(e.wrapTx(e.pool))
	campaign, err := q.ClaimDueReplayCampaign(ctx)
	if err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return false, nil
		}
		return false, err
	}

	claimToken := e.newID()
	item, err := q.ClaimNextReplayCampaignItem(ctx, store.ClaimNextReplayCampaignItemParams{
		ClaimToken: pgtype.Text{String: claimToken, Valid: true},
		CampaignID: campaign.ID,
	})
	if err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			// No pending work: complete the campaign if nothing is in flight.
			completed, err := q.CompleteReplayCampaignIfExhausted(ctx, campaign.ID)
			if err != nil {
				if !errors.Is(err, pgx.ErrNoRows) {
					return true, err
				}
				return true, nil
			}
			e.auditCampaignCompleted(ctx, completed)
			return true, nil
		}
		return true, err
	}

	// A paused workflow holds the campaign at this item until it resumes, and
	// so does a pause state that cannot be read. No row means an ad-hoc run.
	status, err := q.GetDeadLetterWorkflowStatus(ctx, store.GetDeadLetterWorkflowStatusParams{
		OrgID: campaign.OrgID, ID: item.DeadLetterID,
	})
	if (err == nil && status != "active") || (err != nil && !errors.Is(err, pgx.ErrNoRows)) {
		release := q.ReleaseReplayCampaignItem(ctx, store.ReleaseReplayCampaignItemParams{
			ID: item.ID, ClaimToken: pgtype.Text{String: claimToken, Valid: true},
		})
		if err != nil {
			return true, errors.Join(fmt.Errorf("read workflow pause state: %w", err), release)
		}
		return true, release
	}

	// Per-item fault isolation: a failed replay settles the item and moves
	// on; it never wedges the campaign.
	var itemError pgtype.Text
	status = "replayed"
	if err := e.RedriveDeadLetterWithOptions(ctx, campaign.OrgID, item.DeadLetterID, RedriveOptions{Actor: campaign.CreatedBy}); err != nil {
		status = "failed"
		itemError = pgtype.Text{String: err.Error(), Valid: true}
	}
	settled, err := q.SettleReplayCampaignItem(ctx, store.SettleReplayCampaignItemParams{
		Status: status, Error: itemError, ID: item.ID,
		ClaimToken: pgtype.Text{String: claimToken, Valid: true},
	})
	if err != nil {
		return true, err
	}
	// A stale claim was reclaimed; the new claimant settles and counts the item.
	if settled == 0 {
		return true, nil
	}
	itemAction := audit.Action("recovery.campaign.item_replayed")
	itemMetadata := map[string]any{"campaignId": campaign.ID, "position": item.Position}
	if status == "failed" {
		itemAction = "recovery.campaign.item_failed"
		itemMetadata["error"] = itemError.String
	}
	e.audit.SystemWrite(ctx, e.pool, campaign.OrgID, campaign.CreatedBy, itemAction, audit.Options{
		TargetType: "dlq", TargetID: item.DeadLetterID, Metadata: itemMetadata,
	})
	// A drained cohort completes without waiting one extra pacing period.
	completed, err := q.CompleteReplayCampaignIfExhausted(ctx, campaign.ID)
	if err != nil {
		if !errors.Is(err, pgx.ErrNoRows) {
			return true, err
		}
		return true, nil
	}
	e.auditCampaignCompleted(ctx, completed)
	return true, nil
}

// RunReplayCampaignPump polls the due clock until the context ends. The
// poll only bounds how quickly a newly due campaign is noticed; pacing
// itself lives in the dispatch claim.
func (e *Engine) RunReplayCampaignPump(ctx context.Context, poll time.Duration, logger *slog.Logger) {
	ticker := time.NewTicker(poll)
	defer ticker.Stop()
	for {
		select {
		case <-ctx.Done():
			return
		case <-ticker.C:
		}
		started := time.Now()
		var passErr error
		for {
			dispatched, err := e.ProcessDueReplayCampaignStep(ctx)
			if err != nil {
				if ctx.Err() == nil {
					logger.Error("replay campaign step failed", "error", err)
				}
				passErr = err
				break
			}
			if !dispatched {
				break
			}
		}
		observability.ObserveSweepPass(observability.SweepReplayCampaignPump, started, passErr)
	}
}
