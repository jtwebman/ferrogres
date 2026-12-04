-- generate_series(timestamp[tz]) row estimates (generate_series_timestamp_support)
explain (costs off, analyze off) select * from generate_series(timestamptz '2024-02-01', timestamptz '2024-03-01', interval '7 day') g(s);
explain select * from generate_series(timestamp '2024-02-01', timestamp '2024-03-01', interval '1 day') g(s);
explain select * from generate_series(timestamptz '2024-03-01', timestamptz '2024-02-01', interval '-1 day', 'UTC') g(s);
