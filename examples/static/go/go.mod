module example.org/indicis-static

go 1.22

require (
	github.com/jmylchreest/indicis/embed/go v0.0.0
	github.com/jmylchreest/indicis/go v0.0.0
)

require github.com/ebitengine/purego v0.10.2 // indirect

replace github.com/jmylchreest/indicis/go => ../../../go

replace github.com/jmylchreest/indicis/embed/go => ../../../embed/go
