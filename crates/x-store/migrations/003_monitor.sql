-- 지표 기록, 배터리 건강. 배포 전까지는 이 파일을 직접 채운다. 배포한 뒤에는 고치지 않고 새 번호를 더한다.
-- 시각은 모두 UTC 유닉스 초. 표본이 없던 구간은 행이 없다(0으로 채우지 않는다).
CREATE TABLE IF NOT EXISTS monitor_series (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE
);
CREATE TABLE IF NOT EXISTS monitor_raw (
    series INTEGER NOT NULL,
    ts INTEGER NOT NULL,
    value REAL NOT NULL,
    PRIMARY KEY (series, ts)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS monitor_1m (
    series INTEGER NOT NULL,
    ts INTEGER NOT NULL,
    avg REAL NOT NULL,
    max REAL NOT NULL,
    PRIMARY KEY (series, ts)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS monitor_15m (
    series INTEGER NOT NULL,
    ts INTEGER NOT NULL,
    avg REAL NOT NULL,
    max REAL NOT NULL,
    PRIMARY KEY (series, ts)
) WITHOUT ROWID;
-- 어디까지 집계했는지 (계층별 끝 시각).
CREATE TABLE IF NOT EXISTS monitor_mark (
    layer TEXT PRIMARY KEY,
    ts INTEGER NOT NULL
);
-- kind = 'health': key는 날(1970년부터), value는 최대 용량 %, extra는 사이클 수.
-- kind = 'rate': key는 관측 시각, value는 1%당 초.
CREATE TABLE IF NOT EXISTS power_battery (
    kind TEXT NOT NULL,
    key INTEGER NOT NULL,
    value REAL NOT NULL,
    extra INTEGER,
    PRIMARY KEY (kind, key)
);
