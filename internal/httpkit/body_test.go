package httpkit

import (
	"encoding/json"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestDecodeBodyNumbersKeepsIntegerDigitsAndStaysStrict(t *testing.T) {
	var got struct {
		Attrs map[string]any `json:"attrs"`
	}
	req := httptest.NewRequest("PUT", "/", strings.NewReader(`{"attrs":{"id":9007199254740993}}`))
	if err := DecodeBodyNumbers(req, &got); err != nil {
		t.Fatal(err)
	}
	if n, ok := got.Attrs["id"].(json.Number); !ok || n.String() != "9007199254740993" {
		t.Fatalf("got %T %v", got.Attrs["id"], got.Attrs["id"])
	}
	for _, body := range []string{`{"attrs":{},"extra":1}`, `{"attrs":{}} {}`} {
		if err := DecodeBodyNumbers(httptest.NewRequest("PUT", "/", strings.NewReader(body)), &got); err == nil {
			t.Fatalf("strict decoding must reject %s", body)
		}
	}
}
