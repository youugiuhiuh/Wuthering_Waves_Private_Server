//go:build !linux && !windows

package main

import "errors"

func platformElevated() bool { return false }

func platformLaunchElevated(_, _, _, _ string) error {
	return errors.New("hosts elevation is not supported on this platform")
}
