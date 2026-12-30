; Functions as the LLVM lowering will write them, for the unwinder's tests (`tests/unwind.rs`):
; frame pointers kept, an unwind table each, and a personality nothing calls, since the
; runtime finds the landing pads itself (`moddil_rt::landing`).

declare void @moddil_rt_raise(i8)
declare void @fx_note(i64)
declare i64 @fx_opaque(i64)
declare i32 @moddil_personality(...)

; Throws: its frame is the first the walk leaves.
define void @fx_throw(i8 %status) #0 {
  call void @moddil_rt_raise(i8 %status)
  unreachable
}

; A frame with no landing pad, which keeps values in callee-saved registers of its own: the
; walk gives its caller's back from where this frame saved them.
define void @fx_through(i8 %status) #0 {
  %k = call i64 @fx_opaque(i64 40)
  %l = call i64 @fx_opaque(i64 50)
  %m = call i64 @fx_opaque(i64 60)
  call void @fx_throw(i8 %status)
  call void @fx_note(i64 %k)
  call void @fx_note(i64 %l)
  call void @fx_note(i64 %m)
  ret void
}

; Keeps three values across the call that unwinds, which its cleanup reads, and throws on.
define i64 @fx_cleans(i64 %a, i64 %b, i8 %status) #0 personality ptr @moddil_personality {
entry:
  %x = call i64 @fx_opaque(i64 %a)
  %y = call i64 @fx_opaque(i64 %b)
  %z = call i64 @fx_opaque(i64 %x)
  invoke void @fx_through(i8 %status)
          to label %ok unwind label %pad

ok:
  %s = add i64 %x, %y
  %t = add i64 %s, %z
  ret i64 %t

pad:
  %e = landingpad { ptr, i32 }
          cleanup
  call void @fx_note(i64 %x)
  call void @fx_note(i64 %y)
  call void @fx_note(i64 %z)
  call void @moddil_rt_raise(i8 %status)
  unreachable
}

; A second frame with a cleanup, and a floating-point value kept across the call (in a
; callee-saved vector register where the platform has them).
define i64 @fx_outer(i64 %a, double %d, i8 %status) #0 personality ptr @moddil_personality {
entry:
  %x = call i64 @fx_opaque(i64 %a)
  %r = invoke i64 @fx_cleans(i64 %a, i64 %x, i8 %status)
          to label %ok unwind label %pad

ok:
  ret i64 %r

pad:
  %e = landingpad { ptr, i32 }
          cleanup
  %w = add i64 %x, 1000
  call void @fx_note(i64 %w)
  %f = fptosi double %d to i64
  call void @fx_note(i64 %f)
  call void @moddil_rt_raise(i8 %status)
  unreachable
}

; A shim: catches whatever unwinds out of the code it calls, and returns its status.
define i64 @fx_catch(i64 %a, double %d, i8 %status) #0 personality ptr @moddil_personality {
entry:
  %r = invoke i64 @fx_outer(i64 %a, double %d, i8 %status)
          to label %ok unwind label %pad

ok:
  ret i64 %r

pad:
  %e = landingpad { ptr, i32 }
          catch ptr null
  %p = extractvalue { ptr, i32 } %e, 0
  %sel = extractvalue { ptr, i32 } %e, 1
  %pi = ptrtoint ptr %p to i64
  %si = zext i32 %sel to i64
  %hi = shl i64 %si, 8
  %both = or i64 %pi, %hi
  %neg = sub i64 0, %both
  ret i64 %neg
}

attributes #0 = { noinline uwtable "frame-pointer"="all" "disable-tail-calls"="true" }
