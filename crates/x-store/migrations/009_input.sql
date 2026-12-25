-- 본 적 있는 입력 장치 (specs/07 §8.8). 배포 전까지는 이 파일을 직접 채운다. 배포한 뒤에는 고치지 않고 새 번호를 더한다.
-- OS 포인터 설정의 원래 값은 recovery_ledger(module = 'input')에 있다.
CREATE TABLE input_devices (
    key TEXT NOT NULL PRIMARY KEY,
    name TEXT NOT NULL,
    class TEXT NOT NULL,
    alias TEXT,
    last_seen INTEGER NOT NULL
);
