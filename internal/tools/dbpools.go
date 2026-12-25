package tools

import (
	"context"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"sync"
	"time"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgtype"
	"github.com/jackc/pgx/v5/pgxpool"
	"github.com/prometheus/client_golang/prometheus"
	"github.com/prometheus/client_golang/prometheus/promauto"

	"github.com/johnny4young/janusly/internal/config"
)

var (
	errDbPoolExhausted   = errors.New("db_pool_exhausted")
	errDbPoolsClosed     = errors.New("db_pools_closed")
	errDbPoolNeedsConfig = errors.New("db_pool_needs_config")
	metricDbToolPools    = promauto.NewGauge(prometheus.GaugeOpts{
		Name: "janusly_db_tool_pools",
		Help: "Live external db-tool pools, including retired pools still draining.",
	})
)

// A lease spans acquisition, transaction and rollback. Retirement prevents new
// leases; the final caller closes the pool, outside the cache lock. No reaper or
// unbounded per-rotation goroutine is needed, and in-flight work keeps its pool.
type dbPoolLease struct {
	pool    *pgxpool.Pool
	release func()
	once    sync.Once
}

func (l *dbPoolLease) Release() { l.once.Do(l.release) }

type dbPoolEntry struct {
	pool             *pgxpool.Pool
	key, orgID       string
	fingerprint      [32]byte
	touchedAt        time.Time
	leases           int
	retired, closing bool
}

// DBPools owns the external database connections of one runtime. Construct it
// once, share it across producers, and Close it only after producers stop.
// Its zero value is not usable.
type DBPools struct {
	maxPools int
	mu       sync.Mutex
	entries  map[string]*dbPoolEntry
	live     map[*dbPoolEntry]struct{}
	closed   bool
	drained  chan struct{}
}

// NewDBPools captures a process cap without reading environment or dialing a DB.
func NewDBPools(maxPools int) (*DBPools, error) {
	if maxPools < 1 || maxPools > config.MaxDBToolProcessPools {
		return nil, errors.New("external database pool limit must be in [1, 500]")
	}
	return &DBPools{maxPools: maxPools, entries: make(map[string]*dbPoolEntry), live: make(map[*dbPoolEntry]struct{}), drained: make(chan struct{})}, nil
}

func (c *DBPools) acquire(ctx context.Context, orgID, credentialName, dsn string) (*dbPoolLease, error) {
	key := orgID + "\x00" + credentialName
	fingerprint := sha256.Sum256([]byte(dsn))
	var config *pgxpool.Config
	for {
		c.mu.Lock()
		lease, victim, err := c.acquireLocked(ctx, key, orgID, fingerprint, config)
		c.mu.Unlock()
		if errors.Is(err, errDbPoolNeedsConfig) {
			if config, err = dbToolPoolConfig(dsn); err != nil {
				return nil, err
			}
			continue
		}
		if victim == nil {
			return lease, err
		}
		// Idle eviction or idle rotation can free capacity synchronously without
		// delaying any other tenant on the mutex. Count it until Close returns.
		c.closeEntry(victim)
	}
}

// Parsing may read local pg service/password configuration; keep it outside
// the mutex. The credential value never appears in cache errors or metrics.
func dbToolPoolConfig(dsn string) (*pgxpool.Config, error) {
	config, err := pgxpool.ParseConfig(dsn)
	if err != nil {
		return nil, errors.New("invalid postgres credential value")
	}
	config.MaxConns, config.MinConns, config.MinIdleConns = 1, 0, 0
	config.ConnConfig.ConnectTimeout = 10 * time.Second
	config.AfterConnect = func(_ context.Context, conn *pgx.Conn) error {
		registerDbTextTypes(conn.TypeMap())
		return nil
	}
	return config, nil
}

func registerDbTextTypes(types *pgtype.Map) {
	types.RegisterTypes([]*pgtype.Type{
		{Name: "text", OID: pgtype.TextOID, Codec: dbTextCodec{}},
		{Name: "varchar", OID: pgtype.VarcharOID, Codec: dbTextCodec{}},
		{Name: "bpchar", OID: pgtype.BPCharOID, Codec: dbTextCodec{}},
	})
}

// dbTextCodec also encodes a number, which pgx refuses to send to a text
// parameter although workflow JSON often holds a phone or code as one.
type dbTextCodec struct{ pgtype.TextCodec }

func (c dbTextCodec) PlanEncode(types *pgtype.Map, oid uint32, format int16, value any) pgtype.EncodePlan {
	switch value.(type) {
	case int, int8, int16, int32, int64, uint, uint8, uint16, uint32, uint64, float32, float64:
		return dbNumberTextPlan{}
	}
	return c.TextCodec.PlanEncode(types, oid, format, value)
}

type dbNumberTextPlan struct{}

// Encode uses JSON's number form: %v would write 573001234567 as 5.73001234567e+11.
func (dbNumberTextPlan) Encode(value any, buf []byte) ([]byte, error) {
	text, err := json.Marshal(value)
	return append(buf, text...), err
}

// A nil config admits only a cached pool with the same fingerprint; any other
// path asks the caller to parse outside the lock and retry.
func (c *DBPools) acquireLocked(ctx context.Context, key, orgID string, fingerprint [32]byte, config *pgxpool.Config) (*dbPoolLease, *dbPoolEntry, error) {
	if err := ctx.Err(); err != nil {
		return nil, nil, err
	}
	if c.closed {
		return nil, nil, errDbPoolsClosed
	}
	existing := c.entries[key]
	if existing != nil && existing.fingerprint == fingerprint {
		return c.leaseLocked(existing), nil, nil
	}
	if config == nil {
		return nil, nil, errDbPoolNeedsConfig
	}
	if existing != nil && c.retireLocked(existing) {
		return nil, existing, nil
	}
	// Retired pools still own a physical slot. Only idle same-org LRU entries
	// may be evicted; never close a busy victim or steal another tenant's pool.
	orgCount := 0
	var oldest *dbPoolEntry
	for entry := range c.live {
		if entry.orgID != orgID {
			continue
		}
		orgCount++
		if !entry.retired && entry.leases == 0 && (oldest == nil || entry.touchedAt.Before(oldest.touchedAt)) {
			oldest = entry
		}
	}
	if orgCount >= dbMaxOrgPools {
		if oldest == nil {
			return nil, nil, errDbPoolExhausted
		}
		c.retireLocked(oldest)
		return nil, oldest, nil
	}
	if len(c.live) >= c.maxPools {
		return nil, nil, errDbPoolExhausted
	}
	// NewWithConfig is lazy: with both minimums zero it constructs the pool
	// without dialing. Admission and publication share one lock, so concurrent
	// creators cannot duplicate a key or oversubscribe the physical pool cap.
	pool, err := pgxpool.NewWithConfig(ctx, config)
	if err != nil {
		return nil, nil, errors.New("could not open external database pool")
	}
	entry := &dbPoolEntry{pool: pool, key: key, orgID: orgID, fingerprint: fingerprint}
	c.entries[key] = entry
	c.live[entry] = struct{}{}
	metricDbToolPools.Inc()
	return c.leaseLocked(entry), nil, nil
}

func (c *DBPools) leaseLocked(entry *dbPoolEntry) *dbPoolLease {
	entry.leases++
	entry.touchedAt = time.Now()
	return &dbPoolLease{pool: entry.pool, release: func() { c.release(entry) }}
}

// retireLocked transfers closure ownership only when the last lease is gone.
func (c *DBPools) retireLocked(entry *dbPoolEntry) bool {
	delete(c.entries, entry.key)
	entry.retired = true
	if entry.leases == 0 && !entry.closing {
		entry.closing = true
		return true
	}
	return false
}

func (c *DBPools) release(entry *dbPoolEntry) {
	c.mu.Lock()
	entry.leases--
	closeNow := entry.retired && entry.leases == 0 && !entry.closing
	if closeNow {
		entry.closing = true
	}
	c.mu.Unlock()
	if closeNow {
		c.closeEntry(entry)
	}
}

func (c *DBPools) closeEntry(entry *dbPoolEntry) {
	entry.pool.Close()
	c.mu.Lock()
	defer c.mu.Unlock()
	delete(c.live, entry)
	metricDbToolPools.Dec()
	if c.closed && len(c.live) == 0 {
		close(c.drained)
	}
}

// Close stops admission and waits for all leases to drain. It is idempotent.
func (c *DBPools) Close() {
	c.mu.Lock()
	var idle []*dbPoolEntry
	if !c.closed {
		c.closed = true
		for _, entry := range c.entries {
			if c.retireLocked(entry) {
				idle = append(idle, entry)
			}
		}
		if len(c.live) == 0 {
			close(c.drained)
		}
	}
	c.mu.Unlock()
	for _, entry := range idle {
		c.closeEntry(entry)
	}
	<-c.drained
}
