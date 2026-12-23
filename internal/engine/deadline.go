// Running-node execution deadlines (capped strictly below the reaper threshold),
// liveness heartbeats (run_nodes.heartbeat_at), and cooperative run cancellation.
package engine

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"time"

	"github.com/jackc/pgx/v5"

	"github.com/johnny4young/janusly/internal/store"
)

const (
	defaultNodeHeartbeatInterval = 30 * time.Second
	heartbeatTickTimeout         = 5 * time.Second
	// Work whose length the workflow author decides gets no budget of its own:
	// the reaper cap is its limit, so raising the threshold raises it too.
	reaperBoundDeadline = 365 * 24 * time.Hour
)

var (
	errRunCancelled          = errors.New("run cancelled")
	errNodeExecutionDeadline = errors.New("node execution deadline exceeded")
	errClaimLost             = errors.New("node claim lost")
)

// nodeTypeDeadline returns the default wall-clock execution budget for a node
// type before capping against the reaper's effective stall threshold.
func nodeTypeDeadline(nodeType string) time.Duration {
	switch nodeType {
	case "multi_agent", "agent", "loop":
		return reaperBoundDeadline
	case "mcp_tool":
		return 15 * time.Minute
	case "http", "tool":
		return 11 * time.Minute
	case "ai":
		return 10 * time.Minute
	case "noop", "transform", "condition", "router", "router_llm",
		"parallel_fork", "join", "wait_until", "approval", "human_form",
		"webhook", "subworkflow", "schedule",
		"webhook_received", "email_received", "file_dropped",
		"mcp_server_event", "pagerduty_incident":
		return 2 * time.Minute
	default:
		return 5 * time.Minute
	}
}

// capDeadlineToReaper keeps every node's execution deadline strictly below the
// reaper threshold so a hung node times out cleanly rather than being reaped as
// a dead worker while still executing.
func capDeadlineToReaper(desired, reaperThreshold time.Duration) time.Duration {
	if reaperThreshold <= 0 {
		return desired
	}
	if reaperThreshold == 1 {
		return 1
	}
	margin := min(time.Minute, reaperThreshold/10)
	if margin <= 0 {
		margin = 1
	}
	ceiling := reaperThreshold - margin
	if ceiling <= 0 {
		ceiling = reaperThreshold - 1
	}
	return min(desired, ceiling)
}

func (e *Engine) nodeDeadline(nodeType string) time.Duration {
	desired := nodeTypeDeadline(nodeType)
	if e.nodeExecutionDeadline > 0 {
		desired = e.nodeExecutionDeadline
	}
	return capDeadlineToReaper(desired, e.reaper.EffectiveThreshold())
}

func (e *Engine) heartbeatInterval() time.Duration {
	if e.nodeHeartbeatInterval > 0 {
		return e.nodeHeartbeatInterval
	}
	interval := defaultNodeHeartbeatInterval
	if threshold := e.reaper.EffectiveThreshold(); threshold > 0 {
		if quarter := threshold / 4; quarter > 0 && quarter < interval {
			interval = quarter
		}
	}
	return max(interval, 10*time.Millisecond)
}

// abortedAfterWrite reports whether an interrupted executor may have written.
func abortedAfterWrite(cause error) bool {
	var existing *ExecError
	if errors.As(cause, &existing) && existing.WriteSide {
		return true
	}
	flagged, ok := cause.(interface{ ErrorWriteSide() bool })
	return ok && flagged.ErrorWriteSide() || errorCarriesWriteSide(cause)
}

func nodeExecutionDeadlineError(deadline time.Duration, cause error) error {
	return &ExecError{
		Message:   fmt.Sprintf("Node execution deadline exceeded after %s", deadline.Round(time.Millisecond)),
		Name:      "NodeTimeoutError",
		Code:      "NODE_TIMEOUT",
		WriteSide: abortedAfterWrite(cause),
	}
}

func (e *Engine) registerInFlight(runID string, cancel context.CancelCauseFunc) func() {
	e.inFlightMu.Lock()
	if e.inFlight == nil {
		e.inFlight = map[string]map[uint64]context.CancelCauseFunc{}
	}
	e.inFlightNextID++
	token := e.inFlightNextID
	byRun := e.inFlight[runID]
	if byRun == nil {
		byRun = map[uint64]context.CancelCauseFunc{}
		e.inFlight[runID] = byRun
	}
	byRun[token] = cancel
	e.inFlightMu.Unlock()
	return func() {
		e.inFlightMu.Lock()
		if byRun := e.inFlight[runID]; byRun != nil {
			delete(byRun, token)
			if len(byRun) == 0 {
				delete(e.inFlight, runID)
			}
		}
		e.inFlightMu.Unlock()
	}
}

func (e *Engine) cancelInFlightRun(runID string) {
	if runID == "" {
		return
	}
	e.inFlightMu.Lock()
	byRun := e.inFlight[runID]
	cancels := make([]context.CancelCauseFunc, 0, len(byRun))
	for _, cancel := range byRun {
		cancels = append(cancels, cancel)
	}
	e.inFlightMu.Unlock()
	for _, cancel := range cancels {
		cancel(errRunCancelled)
	}
}

// startNodeHeartbeat runs a supervised liveness loop for one claimed node. The
// returned stop function cancels the loop and waits for it to exit so no
// goroutine can leak past executeClaim.
func (e *Engine) startNodeHeartbeat(
	parentCtx, execCtx context.Context,
	claim ClaimedNode,
	cancelExec context.CancelCauseFunc,
	logger *slog.Logger,
) func() {
	if e.pool == nil {
		return func() {}
	}
	hbCtx, stop := context.WithCancel(parentCtx)
	interval := e.heartbeatInterval()
	done := make(chan struct{})
	go func() {
		defer close(done)
		ticker := time.NewTicker(interval)
		defer ticker.Stop()
		q := store.New(e.pool)
		for {
			select {
			case <-hbCtx.Done():
				return
			case <-execCtx.Done():
				return
			case <-ticker.C:
			}
			tickCtx, cancelTick := context.WithTimeout(hbCtx, heartbeatTickTimeout)
			runStatus, err := q.TouchRunningNodeHeartbeat(tickCtx, store.TouchRunningNodeHeartbeatParams{
				RunID:           claim.RunID,
				NodeID:          claim.NodeID,
				ClaimGeneration: claim.generation,
			})
			cancelTick()
			if err != nil {
				if errors.Is(err, pgx.ErrNoRows) {
					cancelExec(errClaimLost)
					return
				}
				if hbCtx.Err() == nil && execCtx.Err() == nil {
					logger.Warn("node heartbeat failed",
						"runId", claim.RunID, "nodeId", claim.NodeID, "error", err)
				}
				continue
			}
			if runStatus == "cancelled" {
				cancelExec(errRunCancelled)
				return
			}
		}
	}()
	return func() {
		stop()
		<-done
	}
}
