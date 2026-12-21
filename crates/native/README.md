# Indicis native bridge

This private static library supplies synchronous batch and resident entry points to the [Go client](../../go/native.go). See the [build and ownership contract](../../docs/embedded.md). The core and CLI retain the workspace ban on unsafe code. This crate permits linker export attributes on the two versioned functions. It contains no unsafe blocks.
