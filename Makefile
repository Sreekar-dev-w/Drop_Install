# DropInstall — installation rules shared by every packaging format.
#
#   make install PREFIX=/usr DESTDIR=/tmp/pkg
#
# Nothing here needs root: packagers set DESTDIR, and end users installing
# to ~/.local can set PREFIX=~/.local.

PREFIX  ?= /usr
BINDIR  ?= $(PREFIX)/bin
DATADIR ?= $(PREFIX)/share

APP_ID      := io.github.dropinstall.DropInstall
DESKTOP     := $(APP_ID).desktop
METAINFO    := $(APP_ID).metainfo.xml
MIME_XML    := dropinstall.xml
ICON        := $(APP_ID).svg
ORB_LICENSE := thinking-orbs.MIT.txt
TAHOE_LICENSE := mactahoe.MIT.txt
BINARY      := dropinstall

INSTALL     ?= install
INSTALL_BIN := $(INSTALL) -Dm755
INSTALL_DATA := $(INSTALL) -Dm644

.PHONY: all install uninstall

all:
	@echo "Use 'cargo build --release' to build; 'make install' to install."

install:
	$(INSTALL_BIN) target/release/$(BINARY) $(DESTDIR)$(BINDIR)/$(BINARY)
	$(INSTALL_DATA) data/$(DESKTOP) $(DESTDIR)$(DATADIR)/applications/$(DESKTOP)
	$(INSTALL_DATA) data/$(METAINFO) $(DESTDIR)$(DATADIR)/metainfo/$(METAINFO)
	$(INSTALL_DATA) data/$(MIME_XML) $(DESTDIR)$(DATADIR)/mime/packages/$(MIME_XML)
	$(INSTALL_DATA) data/icons/hicolor/scalable/apps/$(ICON) \
		$(DESTDIR)$(DATADIR)/icons/hicolor/scalable/apps/$(ICON)
	$(INSTALL_DATA) docs/licenses/$(ORB_LICENSE) $(DESTDIR)$(DATADIR)/doc/dropinstall/$(ORB_LICENSE)
	$(INSTALL_DATA) docs/licenses/$(TAHOE_LICENSE) $(DESTDIR)$(DATADIR)/doc/dropinstall/$(TAHOE_LICENSE)

uninstall:
	rm -f $(DESTDIR)$(BINDIR)/$(BINARY)
	rm -f $(DESTDIR)$(DATADIR)/applications/$(DESKTOP)
	rm -f $(DESTDIR)$(DATADIR)/metainfo/$(METAINFO)
	rm -f $(DESTDIR)$(DATADIR)/mime/packages/$(MIME_XML)
	rm -f $(DESTDIR)$(DATADIR)/icons/hicolor/scalable/apps/$(ICON)
	rm -f $(DESTDIR)$(DATADIR)/doc/dropinstall/$(ORB_LICENSE)
	rm -f $(DESTDIR)$(DATADIR)/doc/dropinstall/$(TAHOE_LICENSE)
