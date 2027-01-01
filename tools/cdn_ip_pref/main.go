package main

import (
	"embed"
	"log"
	"os"
	"runtime"

	"github.com/wailsapp/wails/v3/pkg/application"
	"github.com/wailsapp/wails/v3/pkg/events"
	"github.com/wailsapp/wails/v3/pkg/icons"
)

//go:embed all:frontend/dist
var assets embed.FS

//go:embed build/tray.png
var trayIcon []byte

func main() {
	background := false
	for _, arg := range os.Args[1:] {
		switch arg {
		case "--scheduled-apply":
			os.Exit(handleScheduledApply(os.Args))
		case "--background":
			background = true
		}
	}
	if code := handleElevatedArgs(os.Args); code >= 0 {
		os.Exit(code)
	}
	appSvc := NewAppService("")
	app := application.New(application.Options{
		Name:        "cdn-ip-pref",
		Description: "Cloudflare edge IP preference for hosts",
		Services: []application.Service{
			application.NewService(appSvc),
		},
		Assets: application.AssetOptions{
			Handler: application.AssetFileServerFS(assets),
		},
		Mac: application.MacOptions{
			ApplicationShouldTerminateAfterLastWindowClosed: false,
		},
	})
	appSvc.app = app

	window := app.Window.NewWithOptions(application.WebviewWindowOptions{
		Title:            "CDN IP Pref",
		Width:            1080,
		Height:           760,
		MinWidth:         760,
		MinHeight:        520,
		Hidden:           background,
		BackgroundColour: application.NewRGB(15, 20, 28),
		URL:              "/",
		Windows: application.WindowsWindow{
			HiddenOnTaskbar: false,
		},
	})
	window.RegisterHook(events.Common.WindowClosing, func(e *application.WindowEvent) {
		window.Hide()
		e.Cancel()
	})

	tray := app.SystemTray.New()
	if runtime.GOOS == "darwin" {
		tray.SetTemplateIcon(icons.SystrayMacTemplate)
	} else {
		tray.SetIcon(trayIcon)
	}
	tray.SetTooltip("CDN IP Pref")

	menu := app.Menu.New()
	showItem := menu.Add("显示窗口")
	showItem.OnClick(func(_ *application.Context) {
		window.Show()
		window.Focus()
	})
	menu.AddSeparator()
	menu.Add("立即优选并写入").OnClick(func(_ *application.Context) {
		go func() {
			res, _ := appSvc.Apply()
			_ = res
		}()
	})
	menu.Add("仅测速（不写入）").OnClick(func(_ *application.Context) {
		go func() {
			_, _ = appSvc.DryRun()
		}()
	})
	menu.Add("回滚上次备份").OnClick(func(_ *application.Context) {
		go func() {
			_ = appSvc.Rollback()
		}()
	})
	menu.AddSeparator()
	menu.Add("退出").OnClick(func(_ *application.Context) {
		app.Quit()
	})
	tray.SetMenu(menu)
	tray.OnClick(func() {
		window.Show()
		window.Focus()
	})

	if err := app.Run(); err != nil {
		log.Fatal(err)
	}
}
