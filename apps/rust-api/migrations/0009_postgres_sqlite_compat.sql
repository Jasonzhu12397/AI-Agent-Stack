-- The Rust API grew up on SQLite, where date arithmetic is written as
-- datetime('now', '+30 days') and values are rendered with
-- strftime('%Y-%m-%d %H:%M:%S', column). Those idioms appear in roughly eighty
-- statements across billing, runtime, throttling and export code. Instead of
-- keeping two copies of every statement, the PostgreSQL schema provides the
-- same functions with the same semantics so one statement runs on both engines.
--
-- Return types follow what the statements expect: datetime() yields a
-- timestamptz because every caller compares or stores it as a timestamp, and
-- strftime() yields text because every caller renders it back to the client.

CREATE OR REPLACE FUNCTION datetime(instant text)
RETURNS timestamptz
LANGUAGE sql
STABLE
AS $$
    SELECT CASE
        WHEN lower(btrim(instant)) IN ('now', 'now()') THEN CURRENT_TIMESTAMP
        WHEN lower(btrim(instant)) = 'localtime' THEN CURRENT_TIMESTAMP
        ELSE instant::timestamptz
    END
$$;

-- datetime('now', '+1209600 seconds'): SQLite's single-modifier grammar.
CREATE OR REPLACE FUNCTION datetime(instant text, modifier text)
RETURNS timestamptz
LANGUAGE plpgsql
STABLE
AS $$
DECLARE
    amount integer;
    unit text;
BEGIN
    amount := substring(modifier FROM '[+-]?[0-9]+')::integer;
    unit := lower(btrim(substring(modifier FROM '[a-zA-Z]+[^a-zA-Z]*$')));
    IF amount IS NULL THEN
        RETURN datetime(instant);
    END IF;
    RETURN datetime(instant) + CASE unit
        WHEN 'second' THEN make_interval(secs => amount)
        WHEN 'seconds' THEN make_interval(secs => amount)
        WHEN 'minute' THEN make_interval(mins => amount)
        WHEN 'minutes' THEN make_interval(mins => amount)
        WHEN 'hour' THEN make_interval(hours => amount)
        WHEN 'hours' THEN make_interval(hours => amount)
        WHEN 'day' THEN make_interval(days => amount)
        WHEN 'days' THEN make_interval(days => amount)
        WHEN 'month' THEN make_interval(months => amount)
        WHEN 'months' THEN make_interval(months => amount)
        WHEN 'year' THEN make_interval(years => amount)
        WHEN 'years' THEN make_interval(years => amount)
        ELSE interval '0 seconds'
    END;
END
$$;

-- The formats this code base asks for; anything else falls back to ISO-8601.
CREATE OR REPLACE FUNCTION strftime(format text, value timestamptz)
RETURNS text
LANGUAGE sql
STABLE
AS $$
    SELECT CASE format
        WHEN '%s' THEN (extract(epoch FROM value))::bigint::text
        WHEN '%Y-%m' THEN to_char(value, 'YYYY-MM')
        WHEN '%Y-%m-%d %H:%M:%S' THEN to_char(value, 'YYYY-MM-DD HH24:MI:SS')
        WHEN '%Y-%m-%d %H:%M:%f' THEN to_char(value, 'YYYY-MM-DD HH24:MI:SS.MS')
        WHEN '%Y-%m-%dT%H:%M:%SZ' THEN to_char(value, 'YYYY-MM-DD"T"HH24:MI:SS"Z"')
        WHEN '%Y-%m-%dT%H:%M:%fZ' THEN to_char(value, 'YYYY-MM-DD"T"HH24:MI:SS.MS"Z"')
        ELSE to_char(value AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"')
    END
$$;

-- Columns are sometimes already timestamps rather than text arguments.
CREATE OR REPLACE FUNCTION strftime(format text, value timestamp)
RETURNS text
LANGUAGE sql
STABLE
AS $$ SELECT strftime(format, value::timestamptz) $$;

CREATE OR REPLACE FUNCTION strftime(format text, value date)
RETURNS text
LANGUAGE sql
STABLE
AS $$ SELECT strftime(format, value::timestamptz) $$;
