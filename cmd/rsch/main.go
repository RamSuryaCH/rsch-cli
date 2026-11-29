// Command rsch is the RSCH CLI entry point, so `go install .../cmd/rsch@latest` installs a binary named rsch.
package main

import (
	"github.com/RamSuryaCH/rsch-cli/cmd"
	"github.com/RamSuryaCH/rsch-cli/internal/logging"
)

func main() {
	defer logging.RecoverPanic("main", func() {
		logging.ErrorPersist("Application terminated due to unhandled panic")
	})

	cmd.Execute()
}
