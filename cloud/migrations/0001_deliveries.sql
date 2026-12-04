-- One row per accepted GitHub delivery. A redelivery reuses X-GitHub-Delivery, so the primary key refuses it.
CREATE TABLE deliveries (
  id TEXT PRIMARY KEY,
  received_at INTEGER NOT NULL
);

-- One row per Discord target a delivery reached, so a queue retry never posts the same card twice.
CREATE TABLE sends (
  delivery_id TEXT NOT NULL,
  target TEXT NOT NULL,
  sent_at INTEGER NOT NULL,
  PRIMARY KEY (delivery_id, target)
);

CREATE INDEX deliveries_received_at ON deliveries (received_at);
CREATE INDEX sends_sent_at ON sends (sent_at);
