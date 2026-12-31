# libopus picks its C runtime from an option of its own, whatever flags the
# `cmake` crate gives. It must be the program's, which is inside it: a clean
# Windows does not have the Visual C++ runtime.
set(OPUS_STATIC_RUNTIME ON CACHE BOOL "The C runtime inside the program" FORCE)
