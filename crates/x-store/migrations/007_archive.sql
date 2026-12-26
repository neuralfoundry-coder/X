-- 압축 기록. 배포 전까지는 이 파일을 직접 채운다. 배포한 뒤에는 고치지 않고 새 번호를 더한다.

-- 아카이브 기억 (specs/04 §8.6). 지문만 두고 경로와 이름은 두지 않는다.
CREATE TABLE archive_memory (
    fingerprint TEXT PRIMARY KEY,
    encoding TEXT,
    -- 이 압축 파일의 암호가 비밀 저장소에 있는가. 암호 자체는 두지 않는다.
    has_secret INTEGER NOT NULL DEFAULT 0,
    -- 작업 프로세스가 이 파일에서 연달아 죽은 횟수.
    crashes INTEGER NOT NULL DEFAULT 0,
    used_at INTEGER NOT NULL
);
CREATE INDEX archive_memory_used ON archive_memory (used_at);

-- 진행 중 작업의 스테이징 폴더. 작업이 끝나면 지운다.
CREATE TABLE archive_journal (
    id TEXT PRIMARY KEY,
    staging TEXT NOT NULL,
    started_at INTEGER NOT NULL
);

-- 최근 대상 폴더 5개.
CREATE TABLE archive_recent (
    path TEXT PRIMARY KEY,
    used_at INTEGER NOT NULL
);
