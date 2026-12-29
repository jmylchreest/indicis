module example.org/indicis-bolt

go 1.26.0

require (
	github.com/jmylchreest/indicis/go v0.0.0
	go.etcd.io/bbolt v1.5.1
)

require (
	github.com/ebitengine/purego v0.10.2 // indirect
	github.com/jmylchreest/indicis-go/lib/darwin_amd64 v0.3.0-rc.5 // indirect
	github.com/jmylchreest/indicis-go/lib/darwin_arm64 v0.3.0-rc.5 // indirect
	github.com/jmylchreest/indicis-go/lib/linux_amd64 v0.3.0-rc.5 // indirect
	github.com/jmylchreest/indicis-go/lib/linux_arm64 v0.3.0-rc.5 // indirect
	github.com/jmylchreest/indicis-go/lib/windows_amd64 v0.3.0-rc.5 // indirect
	golang.org/x/sys v0.45.0 // indirect
)

replace github.com/jmylchreest/indicis/go => ../../go
