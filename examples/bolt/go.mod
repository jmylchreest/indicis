module example.org/indicis-bolt

go 1.26.0

require (
	github.com/jmylchreest/indicis/go v0.0.0
	go.etcd.io/bbolt v1.5.1
)

require (
	github.com/ebitengine/purego v0.10.2 // indirect
	golang.org/x/sys v0.45.0 // indirect
)

replace github.com/jmylchreest/indicis/go => ../../go
