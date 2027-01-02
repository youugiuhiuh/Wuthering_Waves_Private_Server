package netdirect

import "testing"

func TestWindowsSelectionRejectsTunnelMetadata(t *testing.T) {
	routes := []WinRoute{
		{Index: 1, Alias: "ProxyAdapter", Metric: 0, IfType: 53, HasInfo: true},
		{Index: 2, Alias: "Ethernet", Metric: 25, IfType: 6, Hardware: true, HasInfo: true},
		{Index: 3, Alias: "Adapter3", Metric: 0, IfType: 131, Hardware: true, HasInfo: true},
		{Index: 4, Alias: "Adapter4", Metric: 0, IfType: 24, Hardware: true, HasInfo: true},
		{Index: 5, Alias: "Adapter5", Metric: 0, IfType: 6, Virtual: true, Hardware: true, HasInfo: true},
	}
	out := SelectWindowsInterface(routes)
	if out == nil || out.Index != 2 {
		t.Fatalf("got %+v, want physical Ethernet index 2", out)
	}
}

func TestParseWindowsRouteLines(t *testing.T) {
	out := "1|ProxyAdapter|0|0|53|False|False\r\n" +
		"2|Ethernet|25|5|6|False|True\r\n"
	routes := parseWindowsRoutes(out)
	if len(routes) != 2 {
		t.Fatalf("parsed %d routes", len(routes))
	}
	got := SelectWindowsInterface(routes)
	if got == nil || got.Index != 2 {
		t.Fatalf("got %+v", got)
	}
	if !routes[1].HasInfo || !routes[1].Hardware || routes[1].Metric != 30 {
		t.Fatalf("parsed route metadata = %+v", routes[1])
	}
}
