SELECT line FROM (
  SELECT m.name AS tbl, 0 AS kind, -1 AS position, '' AS idx,
    'table|' || m.name || '|autoincrement=' || (instr(upper(m.sql), 'AUTOINCREMENT') > 0) AS line
  FROM sqlite_schema AS m
  WHERE m.type = 'table' AND m.name NOT LIKE 'sqlite_%'
  UNION ALL
  SELECT m.name, 1, c.cid, '',
    'column|' || m.name || '|' || c.name || '|' || c.type || '|' || c."notnull" || '|' || quote(c.dflt_value) || '|' || c.pk
  FROM sqlite_schema AS m, pragma_table_info(m.name) AS c
  WHERE m.type = 'table' AND m.name NOT LIKE 'sqlite_%'
  UNION ALL
  SELECT m.name, 2, -1, i.name,
    'index|' || m.name || '|' || i.name || '|' || i."unique" || '|' || i.origin || '|' || i.partial || '|' ||
    COALESCE((SELECT group_concat(detail, ',') FROM (
      SELECT x.seqno || ':' || x.cid || ':' || quote(x.name) || ':' || x.desc || ':' || x.coll || ':' || x.key AS detail
      FROM pragma_index_xinfo(i.name) AS x ORDER BY x.seqno
    )), '') || '|' || COALESCE((SELECT sql FROM sqlite_schema WHERE name = i.name), '')
  FROM sqlite_schema AS m, pragma_index_list(m.name) AS i
  WHERE m.type = 'table' AND m.name NOT LIKE 'sqlite_%'
  UNION ALL
  SELECT m.name, 3, f.seq, CAST(f.id AS TEXT),
    'foreign_key|' || m.name || '|' || f.id || '|' || f.seq || '|' || f."table" || '|' ||
    quote(f."from") || '|' || quote(f."to") || '|' || f.on_update || '|' || f.on_delete || '|' || f.match
  FROM sqlite_schema AS m, pragma_foreign_key_list(m.name) AS f
  WHERE m.type = 'table' AND m.name NOT LIKE 'sqlite_%'
  UNION ALL
  SELECT m.name, 4, -1, '', m.type || '|' || m.name
  FROM sqlite_schema AS m
  WHERE m.type IN ('trigger', 'view')
) ORDER BY tbl, kind, idx, position;
