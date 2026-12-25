#include <linux/module.h>
#include <linux/pci.h>
#include <linux/slab.h>

static void *memory;

static int __init probe_init(void)
{
	struct pci_dev *dev = pci_get_device(PCI_VENDOR_ID_SONY, PCI_ANY_ID, NULL);

	pr_info("Sony PCI device: %s\n", dev ? pci_name(dev) : "none");
	pci_dev_put(dev);
	memory = kzalloc(PAGE_SIZE, GFP_KERNEL);
	return memory ? 0 : -ENOMEM;
}

static void __exit probe_exit(void)
{
	kfree(memory);
}

module_init(probe_init);
module_exit(probe_exit);
MODULE_DESCRIPTION("Tests the headers package");
MODULE_LICENSE("GPL");
