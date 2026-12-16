obj-m := trinity_foundation.o
KDIR ?= /lib/modules/6.8.0-149-generic/build

all:
	$(MAKE) -C $(KDIR) M=$(CURDIR) modules

clean:
	$(MAKE) -C $(KDIR) M=$(CURDIR) clean
