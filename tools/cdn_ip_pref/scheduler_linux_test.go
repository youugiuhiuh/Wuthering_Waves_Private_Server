//go:build linux

package main

import (
	"testing"
	"time"
)

func TestParseTimerNextRun(t *testing.T) {
	cases := []struct {
		name string
		in   string
	}{
		{"absolute next", `[{"next":1798785685940629,"left":1798785685940629,"last":1798783885938639,"passed":2944002706,"unit":"cdn-ip-pref-apply.timer","activates":"cdn-ip-pref-apply.service"}]`},
		{"no next", `[{"next":0,"left":0,"unit":"cdn-ip-pref-apply.timer"}]`},
		{"empty list", `[]`},
		{"not json", `-`},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			got := parseTimerNextRun([]byte(c.in))
			if c.name == "absolute next" {
				want := time.UnixMicro(1798785685940629).Format("Mon 2006-01-02 15:04:05 MST")
				if got != want {
					t.Fatalf("got %q want %q", got, want)
				}
				return
			}
			if got != "" {
				t.Fatalf("want empty, got %q", got)
			}
		})
	}
}
