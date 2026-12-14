package engine

import (
	"testing"

	"github.com/johnny4young/janusly/internal/store"
)

func TestEvaluateRolloutEvidence(t *testing.T) {
	cases := []struct {
		name           string
		succeeded      int32
		failed         int32
		minSample      int32
		minRate        int32
		wantSample     int32
		wantRateNil    bool
		wantRate       float64
		wantSufficient bool
	}{
		{
			name:      "zero outcomes is insufficient with nil rate",
			minSample: 5, minRate: 95,
			wantSample: 0, wantRateNil: true, wantSufficient: false,
		},
		{
			name:      "below minimum sample at 100 percent is insufficient",
			succeeded: 2, failed: 0, minSample: 5, minRate: 95,
			wantSample: 2, wantRate: 100, wantSufficient: false,
		},
		{
			name:      "minimum sample reached below success rate is insufficient",
			succeeded: 3, failed: 2, minSample: 5, minRate: 95,
			wantSample: 5, wantRate: 60, wantSufficient: false,
		},
		{
			name:      "exact minimum sample and rate is sufficient",
			succeeded: 19, failed: 1, minSample: 20, minRate: 95,
			wantSample: 20, wantRate: 95, wantSufficient: true,
		},
		{
			name:      "float rounding boundary 29/50 at 58 percent is sufficient",
			succeeded: 29, failed: 21, minSample: 50, minRate: 58,
			wantSample: 50, wantRate: 58, wantSufficient: true,
		},
		{
			name:      "float rounding boundary 57/100 at 57 percent is sufficient",
			succeeded: 57, failed: 43, minSample: 100, minRate: 57,
			wantSample: 100, wantRate: 57, wantSufficient: true,
		},
		{
			name:      "above thresholds is sufficient",
			succeeded: 5, failed: 0, minSample: 5, minRate: 95,
			wantSample: 5, wantRate: 100, wantSufficient: true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			ev := EvaluateRolloutEvidence(store.WorkflowRollout{
				CanarySucceeded:           tc.succeeded,
				CanaryFailed:              tc.failed,
				MinimumSampleSize:         tc.minSample,
				MinimumSuccessRatePercent: tc.minRate,
			})
			if ev.SampleSize != tc.wantSample {
				t.Fatalf("sampleSize = %d, want %d", ev.SampleSize, tc.wantSample)
			}
			if tc.wantRateNil {
				if ev.SuccessRatePercent != nil {
					t.Fatalf("successRatePercent = %v, want nil", *ev.SuccessRatePercent)
				}
			} else if ev.SuccessRatePercent == nil || *ev.SuccessRatePercent != tc.wantRate {
				t.Fatalf("successRatePercent = %v, want %v", ev.SuccessRatePercent, tc.wantRate)
			}
			if ev.Sufficient() != tc.wantSufficient {
				t.Fatalf("Sufficient() = %v, want %v", ev.Sufficient(), tc.wantSufficient)
			}
		})
	}
}
