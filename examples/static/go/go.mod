module example.org/indicis-static

go 1.22

require (
	github.com/jmylchreest/indicis/embed/go v0.0.0
	github.com/jmylchreest/indicis/go v0.0.0
)

require (
	github.com/ebitengine/purego v0.10.2 // indirect
	github.com/jmylchreest/indicis-go/lib/darwin_amd64 v0.3.0-rc.6 // indirect
	github.com/jmylchreest/indicis-go/lib/darwin_arm64 v0.3.0-rc.6 // indirect
	github.com/jmylchreest/indicis-go/lib/linux_amd64 v0.3.0-rc.6 // indirect
	github.com/jmylchreest/indicis-go/lib/linux_arm64 v0.3.0-rc.6 // indirect
	github.com/jmylchreest/indicis-go/lib/windows_amd64 v0.3.0-rc.6 // indirect
)

replace github.com/jmylchreest/indicis/go => ../../../go

replace github.com/jmylchreest/indicis/embed/go => ../../../embed/go
