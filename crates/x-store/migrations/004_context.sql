-- 활동 기록, 규칙 상태. 배포 전까지는 이 파일을 직접 채운다. 배포한 뒤에는 고치지 않고 새 번호를 더한다.
CREATE TABLE context_state (
    key TEXT NOT NULL PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
-- 규칙이 실행되거나 실행되지 않은 한 건. detail에 원인·신호 값·액션 결과가 JSON으로 들어 있다.
CREATE TABLE rule_activity (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts INTEGER NOT NULL,
    rule TEXT NOT NULL,
    event TEXT NOT NULL,
    failed INTEGER NOT NULL,
    detail TEXT NOT NULL
);
CREATE INDEX rule_activity_ts ON rule_activity (ts);
CREATE INDEX rule_activity_rule ON rule_activity (rule, id);
