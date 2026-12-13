-- run with -v loc=<locale name>
set lc_monetary = :'loc';
set lc_numeric = :'loc';
set lc_time = :'loc';
show lc_monetary;
select 1234567.891::money, (-1234567.891)::money, 0::money, 12.5::money, (-0.01)::money;
select '1.234.567,89'::money, '-12,50'::money, '12,5'::money;
select 5::money::numeric, 12::numeric::money, 3::int8::money, 7::int4::money;
select to_char(1234567.891::numeric, '9G999G999D99'), to_char(-1234567.891::numeric, 'L9G999G999D99');
select to_char(1234567.891::numeric, 'FM9G999G999D99'), to_char(-0.5::numeric, 'S9D99'), to_char(0.5::numeric, '9D99S');
select to_char(1234.5::float8, 'L9G999D9'), to_char(1234, 'L9G999'), to_char(1234::int8, '9G999D00'), to_char(1234.5::float4, '9G999D99');
select to_char(-1234.5::numeric, 'L9G999D9PR'), to_char(1234.5::numeric, 'S9G999.99 L');
select to_number('1.234.567,89', '9G999G999D99'), to_number('1,5', '9D9'), to_number('-12,5', 'S99D9'), to_number('12,5-', '99D9S');
select to_number('1,234.5', '9G999D9'), to_number('1,234.5', '9,999.9');
select to_number(to_char(98765.4321::numeric, 'L99G999D9999'), 'L99G999D9999');
select to_char(timestamp '2024-03-05 14:07:09', 'TMDay TMDy TMMonth TMMon'),
       to_char(timestamp '2024-03-05 14:07:09', 'TMday TMdy TMmonth TMmon'),
       to_char(timestamp '2024-03-05 14:07:09', 'TMDAY TMDY TMMONTH TMMON');
select to_char(timestamp '2024-02-29 00:00:00', 'Day Mon DD'), to_char(timestamp '2024-12-25 00:00:00', 'FMTMMonth DD');
select to_char(timestamptz '2024-08-17 10:00:00+00', 'TMDay, TMMonth');
select to_char(d, 'TMMonth TMDay') from generate_series(date '2024-01-01', date '2024-12-31', interval '1 month 1 day') d;
select to_date('15 ' || to_char(date '2024-02-01', 'TMMonth') || ' 2024', 'DD TMMonth YYYY');
select to_date(to_char(date '2024-03-06', 'TMDay TMMon DD YYYY'), 'TMDay TMMon DD YYYY');
select to_timestamp(to_char(date '2024-09-06', 'TMMONTH DD YYYY'), 'TMMonth DD YYYY');
reset lc_monetary;
reset lc_numeric;
reset lc_time;
select 1234567.891::money, to_char(1234567.891::numeric, 'L9G999G999D99'), to_char(date '2024-03-05', 'TMDay TMMonth');
