-- 캡처 기록. 배포 전까지는 이 파일을 직접 채운다. 배포한 뒤에는 고치지 않고 새 번호를 더한다.
-- *_enc 열은 모듈이 암호화한 바이트다(창 제목, 파일 경로, 주석, 인식한 글자, 링크). 키는 OS 비밀 저장소에 있다.
CREATE TABLE captures (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    created_at INTEGER NOT NULL,
    kind TEXT NOT NULL,
    mode TEXT NOT NULL,
    app_id TEXT NOT NULL DEFAULT '',
    app_name TEXT NOT NULL DEFAULT '',
    w INTEGER NOT NULL,
    h INTEGER NOT NULL,
    scale REAL NOT NULL,
    kept INTEGER NOT NULL DEFAULT 0,
    bytes INTEGER NOT NULL DEFAULT 0,
    blob TEXT,
    thumb TEXT,
    title_enc BLOB,
    file_enc BLOB,
    doc_enc BLOB,
    text_enc BLOB,
    link_enc BLOB
);
CREATE INDEX captures_created ON captures (created_at);
