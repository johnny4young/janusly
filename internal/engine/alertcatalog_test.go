package engine

import (
	"go/ast"
	"go/parser"
	"go/token"
	"io/fs"
	"maps"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"testing"
)

// AlertTriggers must be exactly the triggers production code dispatches: an
// entry nobody emits lets an operator save a policy that never pages.
func TestAlertTriggersMatchTheirProducers(t *testing.T) {
	produced := map[string]bool{}
	for _, root := range []string{"../../internal", "../../cmd"} {
		if err := filepath.WalkDir(root, func(path string, entry fs.DirEntry, err error) error {
			if err != nil || !entry.IsDir() || entry.Name() == "testdata" {
				return err
			}
			collectAlertProducers(t, path, produced)
			return nil
		}); err != nil {
			t.Fatal(err)
		}
	}
	if len(produced) == 0 {
		t.Fatal("found no DispatchAlert call: the guard is not reading the producers")
	}
	got, want := slices.Sorted(maps.Keys(AlertTriggers)), slices.Sorted(maps.Keys(produced))
	if !slices.Equal(got, want) {
		t.Fatalf("AlertTriggers = %v\nproducers     = %v", got, want)
	}
}

// collectAlertProducers records the trigger argument of every DispatchAlert
// call in one package, resolving string constants declared in that package.
func collectAlertProducers(t *testing.T, dir string, produced map[string]bool) {
	t.Helper()
	paths, err := filepath.Glob(filepath.Join(dir, "*.go"))
	if err != nil {
		t.Fatal(err)
	}
	fset := token.NewFileSet()
	constants := map[string]string{}
	var calls []*ast.CallExpr
	for _, path := range paths {
		if strings.HasSuffix(path, "_test.go") {
			continue
		}
		file, err := parser.ParseFile(fset, path, nil, 0)
		if err != nil {
			t.Fatal(err)
		}
		ast.Inspect(file, func(node ast.Node) bool {
			switch n := node.(type) {
			case *ast.GenDecl:
				if n.Tok == token.CONST {
					collectStringConstants(n, constants)
				}
			case *ast.CallExpr:
				if sel, ok := n.Fun.(*ast.SelectorExpr); ok && sel.Sel.Name == "DispatchAlert" {
					calls = append(calls, n)
				}
			}
			return true
		})
	}
	for _, call := range calls {
		var trigger string
		if len(call.Args) == 4 {
			trigger = stringLiteral(call.Args[2])
			if ident, ok := call.Args[2].(*ast.Ident); ok {
				trigger = constants[ident.Name]
			}
		}
		if trigger == "" {
			t.Errorf("%s: pass the trigger as a string literal or a constant of this package", fset.Position(call.Pos()))
			continue
		}
		produced[trigger] = true
	}
}

func collectStringConstants(decl *ast.GenDecl, into map[string]string) {
	for _, spec := range decl.Specs {
		values, ok := spec.(*ast.ValueSpec)
		if !ok {
			continue
		}
		for i, name := range values.Names {
			if i < len(values.Values) {
				if text := stringLiteral(values.Values[i]); text != "" {
					into[name.Name] = text
				}
			}
		}
	}
}

func stringLiteral(expr ast.Expr) string {
	lit, ok := expr.(*ast.BasicLit)
	if !ok || lit.Kind != token.STRING {
		return ""
	}
	text, _ := strconv.Unquote(lit.Value)
	return text
}

func TestAlertPolicyMatchesErrorSignaturePattern(t *testing.T) {
	const signature = "http|Missing secret: PROD_KEY"
	long := strings.Repeat("x", 300)
	for _, tc := range []struct {
		name, signature, pattern string
		want                     bool
	}{
		{"wildcard suffix", signature, "Missing secret: *", true},
		{"wildcard in the middle", signature, "http*PROD_KEY", true},
		{"plain text still matches anywhere", signature, "Missing secret", true},
		{"literal star", "glob * failed", "glob * failed", true},
		{"plain text after a star", "** (RuntimeError) gateway rejected card", "gateway", true},
		{"plain text before a star", "db|SELECT * FROM t failed", "SELECT ", true},
		{"wildcard over a star", "x|Missing * secret key", "Missing * key", true},
		{"no match", signature, "zz*", false},
		{"order matters", signature, "PROD_KEY*Missing", false},
		{"pattern over the matcher limit is plain text", "a" + long + "b", long, true},
		{"over the limit and absent", signature, long, false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			got := alertPolicyMatches("dlq.entry_created",
				map[string]any{"errorSignaturePattern": tc.pattern},
				map[string]any{"errorSignature": tc.signature})
			if got != tc.want {
				t.Fatalf("pattern %q on %q = %v, want %v", tc.pattern, tc.signature, got, tc.want)
			}
		})
	}
}
