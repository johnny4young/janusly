package httpkit

import (
	"encoding/json"
	"errors"
	"time"

	"github.com/jackc/pgx/v5/pgconn"
	"github.com/jackc/pgx/v5/pgtype"
)

// TextOrNull projects a nullable text column as its string or JSON null.
func TextOrNull(t pgtype.Text) any {
	if !t.Valid {
		return nil
	}
	return t.String
}

// NonEmptyTextOrNull projects a nullable text column as its string, or JSON
// null when NULL or empty.
func NonEmptyTextOrNull(t pgtype.Text) any {
	if !t.Valid || t.String == "" {
		return nil
	}
	return t.String
}

// TimeOrNull projects an optional instant in the wire's millisecond UTC form.
func TimeOrNull(t *time.Time) any {
	return FormatTimeOrNull(t, "2006-01-02T15:04:05.000Z")
}

// FormatTimeOrNull projects an optional instant in UTC with the given layout.
func FormatTimeOrNull(t *time.Time, layout string) any {
	if t == nil {
		return nil
	}
	return t.UTC().Format(layout)
}

// NonNilStrings returns an empty slice when values is nil so JSON encodes []
// instead of null.
func NonNilStrings(values []string) []string {
	if values == nil {
		return []string{}
	}
	return values
}

// NormalizedRaw turns an absent JSON column into the literal null so the
// wire never carries an empty token.
func NormalizedRaw(raw json.RawMessage) json.RawMessage {
	if len(raw) == 0 {
		return json.RawMessage("null")
	}
	return raw
}

// IsUniqueViolation reports a PostgreSQL unique-constraint failure.
func IsUniqueViolation(err error) bool {
	var pgErr *pgconn.PgError
	return errors.As(err, &pgErr) && pgErr.Code == "23505"
}
