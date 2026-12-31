package main

import (
	"embed"
	"log"
	"os"
	"runtime"
	"time"

	"github.com/wailsapp/wails/v3/pkg/application"
	"github.com/wailsapp/wails/v3/pkg/events"
	"github.com/wailsapp/wails/v3/pkg/icons"

	"github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/internal/config"
)

//go:embed all:frontend/dist
var assets embed.FS

//go:embed build/appicon.png
var trayIcon []byte

func main() {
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

	// Auto-update scheduler: reloads config every 5 seconds so interval edits take effect.
	go func() {
		var lastRun time.Time
		for {
			cfg, err := config.Load(appSvc.GetConfigPath())
			if err == nil && cfg.AutoIntervalHours > 0 {
				wait := time.Duration(cfg.AutoIntervalHours * float64(time.Hour))
				if lastRun.IsZero() {
					lastRun = time.Now()
				}
				if time.Since(lastRun) >= wait {
					if !appSvc.Running() {
						_, _ = appSvc.Apply()
					}
					lastRun = time.Now()
				}
			} else if cfg.AutoIntervalHours <= 0 {
				lastRun = time.Time{}
			}
			time.Sleep(5 * time.Second)
		}
	}()

	if err := app.Run(); err != nil {
		log.Fatal(err)
	}
}
