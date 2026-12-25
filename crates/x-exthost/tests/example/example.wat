;; 시험용 확장. 커맨드 이름의 첫 글자로 할 일을 고른다.
(module
  (import "x:host/ui@1.0.0" "render"
    (func $render (param i32 i32 i32 i32 i32 i32 i32 i32)))
  (import "x:host/ui@1.0.0" "show-hud" (func $hud (param i32 i32)))
  (import "x:host/ui@1.0.0" "close" (func $close))
  (import "x:host/storage@1.0.0" "get" (func $get (param i32 i32 i32)))
  (import "x:host/storage@1.0.0" "set" (func $set (param i32 i32 i32 i32 i32)))
  (import "x:host/commands@1.0.0" "run" (func $command (param i32 i32 i32 i32 i32)))
  (import "x:host/signals@1.0.0" "get" (func $signal (param i32 i32 i32)))
  (memory (export "memory") 1)
  (global $top (mut i32) (i32.const 4096))

  (data (i32.const 0) "Fruits")          ;; 0..6
  (data (i32.const 16) "Search fruits")  ;; 16..29
  (data (i32.const 32) "apple")          ;; 32..37
  (data (i32.const 40) "Apple")          ;; 40..45
  (data (i32.const 48) "pear")           ;; 48..52
  (data (i32.const 56) "Pear")           ;; 56..60
  (data (i32.const 64) "count")          ;; 64..69
  (data (i32.const 72) "saved")          ;; 72..77
  (data (i32.const 80) "empty")          ;; 80..85
  (data (i32.const 96) "power.awake.toggle") ;; 96..114
  (data (i32.const 128) "power.awake.active") ;; 128..146
  (data (i32.const 160) "denied")        ;; 160..166
  (data (i32.const 176) "done")          ;; 176..180
  ;; item 두 개: (id, title, subtitle)
  (data (i32.const 256) "\20\00\00\00\05\00\00\00\28\00\00\00\05\00\00\00\00\00\00\00\00\00\00\00")
  (data (i32.const 280) "\30\00\00\00\04\00\00\00\38\00\00\00\04\00\00\00\00\00\00\00\00\00\00\00")

  (func $alloc (export "cabi_realloc") (param $old i32) (param $oldlen i32) (param $align i32) (param $len i32) (result i32)
    (local $p i32)
    (local.set $p (i32.and (i32.add (global.get $top) (i32.const 7)) (i32.const -8)))
    (global.set $top (i32.add (local.get $p) (local.get $len)))
    (if (i32.gt_u (global.get $top) (i32.mul (memory.size) (i32.const 65536)))
      (then (if (i32.eq (memory.grow (i32.const 16)) (i32.const -1)) (then (unreachable)))))
    (local.get $p))

  ;; 답이 `성공(글자)` 꼴이면 그 글자를, 아니면 준 글자를 알림으로 띄운다.
  (func $say (param $ok i32) (param $else i32) (param $elselen i32)
    (if (local.get $ok)
      (then (call $hud (i32.load (i32.const 516)) (i32.load (i32.const 520))))
      (else (call $hud (local.get $else) (local.get $elselen)))))

  (func (export "run") (param $id i32) (param $len i32) (param $args i32) (param $n i32)
    (local $c i32)
    (local.set $c (i32.load8_u (local.get $id)))
    ;; browse: 목록
    (if (i32.eq (local.get $c) (i32.const 98)) (then
      (call $render (i32.const 0) (i32.const 0) (i32.const 6) (i32.const 16) (i32.const 13)
        (i32.const 256) (i32.const 2) (i32.const 0))))
    ;; spin: 끝나지 않는다
    (if (i32.eq (local.get $c) (i32.const 115)) (then (loop $l (br $l))))
    ;; grow: 메모리 128 MB
    (if (i32.eq (local.get $c) (i32.const 103)) (then (drop (memory.grow (i32.const 2048)))))
    ;; trap
    (if (i32.eq (local.get $c) (i32.const 116)) (then (unreachable)))
    ;; keep: 저장해 둔 값을 알리고 새로 저장한다
    (if (i32.eq (local.get $c) (i32.const 107)) (then
      (call $get (i32.const 64) (i32.const 5) (i32.const 512))
      (call $say (i32.load8_u (i32.const 512)) (i32.const 80) (i32.const 5))
      (call $set (i32.const 64) (i32.const 5) (i32.const 72) (i32.const 5) (i32.const 512))))
    ;; open: X 커맨드를 부른다
    (if (i32.eq (local.get $c) (i32.const 111)) (then (call $open)))
    ;; double: X 커맨드를 두 번 부른다
    (if (i32.eq (local.get $c) (i32.const 100)) (then (call $open) (call $open)))
    ;; huge: 한 프레임에 들어가지 않는 17 MB를 저장하려 한다
    (if (i32.eq (local.get $c) (i32.const 104)) (then
      (drop (memory.grow (i32.const 280)))
      (call $set (i32.const 64) (i32.const 5) (i32.const 0) (i32.const 17825792) (i32.const 512))
      (call $say (i32.load8_u (i32.const 512)) (i32.const 80) (i32.const 5))))
    ;; flood: 부탁을 끝없이 되풀이한다
    (if (i32.eq (local.get $c) (i32.const 102)) (then
      (loop $l (call $signal (i32.const 128) (i32.const 18) (i32.const 512)) (br $l))))
    ;; write: 300번 저장한다
    (if (i32.eq (local.get $c) (i32.const 119)) (then
      (loop $l
        (i32.store (i32.const 200) (i32.add (i32.load (i32.const 200)) (i32.const 1)))
        (call $set (i32.const 64) (i32.const 5) (i32.const 200) (i32.const 4) (i32.const 512))
        (br_if $l (i32.lt_u (i32.load (i32.const 200)) (i32.const 300))))
      (call $hud (i32.const 176) (i32.const 4))))
    ;; many: 메모리를 5 MB 늘린다. 둘째 메모리가 있으면 그것도 늘린다
    (if (i32.eq (local.get $c) (i32.const 109)) (then
      (drop (memory.grow (i32.const 80)))
      (;MORE;)
      (call $hud (i32.const 176) (i32.const 4))))
    ;; peek: 신호를 읽는다
    (if (i32.eq (local.get $c) (i32.const 112)) (then
      (call $signal (i32.const 128) (i32.const 18) (i32.const 512))
      (call $say (i32.load8_u (i32.const 512)) (i32.const 160) (i32.const 6)))))

  ;; 거절되면 이유가 같은 자리에 온다.
  (func $open
    (call $command (i32.const 96) (i32.const 18) (i32.const 0) (i32.const 0) (i32.const 512))
    (call $hud (i32.load (i32.const 516)) (i32.load (i32.const 520))))

  ;; 고르면 그 항목의 ID를 알리고 화면을 닫는다.
  (func (export "on-event") (param $kind i32) (param $p i32) (param $len i32)
    (if (local.get $kind) (then
      (call $hud (local.get $p) (local.get $len))
      (call $close))))

  ;; 질의를 그대로 제목으로 돌려준다.
  (func (export "search") (param $q i32) (param $len i32) (param $limit i32) (result i32)
    (i32.store (i32.const 600) (i32.const 32))
    (i32.store (i32.const 604) (i32.const 5))
    (i32.store (i32.const 608) (local.get $q))
    (i32.store (i32.const 612) (local.get $len))
    (i32.store (i32.const 616) (i32.const 0))
    (i32.store (i32.const 620) (i32.const 0))
    (i32.store (i32.const 592) (i32.const 600))
    (i32.store (i32.const 596) (i32.const 1))
    (i32.const 592)))
