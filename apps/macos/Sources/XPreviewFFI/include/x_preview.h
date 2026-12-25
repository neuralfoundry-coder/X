// crates/x-ffi-preview의 C 경계. 두 쪽을 함께 고친다.
#ifndef X_PREVIEW_H
#define X_PREVIEW_H

/// 열린 파일의 목록(JSON). 돌려받은 값은 `x_preview_free`로 놓는다.
char *_Nullable x_preview_list(int fd, const char *_Nonnull name, const char *_Nonnull lang);
void x_preview_free(char *_Nullable s);

#endif
