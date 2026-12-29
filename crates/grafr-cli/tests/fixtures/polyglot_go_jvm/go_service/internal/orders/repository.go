package orders

import "database/sql"

// BaseRepo provides common database connectivity.
type BaseRepo struct {
	db *sql.DB
}

func (b *BaseRepo) Ping() error {
	return b.db.Ping()
}

// SqlOrderRepo stores orders in Postgres.
type SqlOrderRepo struct {
	BaseRepo
}

// LoadOrder fetches an order row from Postgres.
func (r *SqlOrderRepo) LoadOrder(id string) error {
	_ = r.db.QueryRow("SELECT id, total_cents FROM orders WHERE id = $1", id)
	return nil
}

// SaveOrder inserts a new order row into Postgres.
func (r *SqlOrderRepo) SaveOrder(id string, totalCents int64) error {
	_, err := r.db.Exec("INSERT INTO orders (id, total_cents) VALUES ($1, $2)", id, totalCents)
	return err
}
